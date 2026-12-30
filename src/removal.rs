//! Durable account deletion. A failed panel operation leaves the account fenced
//! for a retry. A snapshot is checked again before any local records are removed.
use crate::*;
use panel::Panel;

const PENDING: &str = "operation_pending";
const REFUSED: &str = "account_protected";

#[derive(Clone, Copy)]
struct Policy {
    cutoff: i64,
    run: i64,
}

#[derive(PartialEq, Clone)]
struct Snapshot {
    accounts: String,
    keys: Vec<Value>,
    payment_count: i64,
    telegram: Option<i64>,
}
fn snapshot(c: &Connection, uid: i64, admins: &[i64], policy: Option<Policy>) -> Result<Snapshot> {
    require(uid > 0, "not_found")?;
    let free = policy.is_some() && edition::free(c)?;
    let group=rows(c,"WITH RECURSIVE accounts(id) AS (
        SELECT id FROM users WHERE id=? AND merged_into_user_id IS NULL
        UNION SELECT u.id FROM users u JOIN accounts a ON u.merged_into_user_id=a.id)
        SELECT u.id,u.telegram_id,u.personal_balance,coalesce(u.last_subscription_at,unixepoch(u.created_at)) AS active,
        u.deletion_pending,u.auto_deletion_pending,u.is_banned FROM users u JOIN accounts a ON u.id=a.id ORDER BY u.id",[uid])?;
    require(!group.is_empty(), "not_found")?;
    let mut telegram = None;
    for user in &group {
        if user["id"] == uid {
            telegram = user["telegram_id"].as_i64()
        }
        require(!admins.contains(&n(&user["telegram_id"])), REFUSED)?;
        if policy.is_some() {
            // Keep moderation decisions, including accounts with revoked issuance.
            require(
                (user["id"] != uid || user["is_banned"] != 1)
                    && (!free || setting(c, &format!("free_revoked_{}", user["id"]))? != "1"),
                REFUSED,
            )?;
        }
        if let Some(policy) = policy {
            require(
                user["active"].as_i64().is_some_and(|t| t <= policy.cutoff)
                    && n(&user["personal_balance"]) <= 0
                    && (user["deletion_pending"] == 0 || user["auto_deletion_pending"] == 1),
                REFUSED,
            )?;
        }
    }
    let accounts = json!(group.iter().map(|u| n(&u["id"])).collect::<Vec<_>>()).to_string();
    let keys = rows(
        c,
        "SELECT id,user_id,server_id,panel_email,sub_id FROM vpn_keys WHERE user_id IN(SELECT value FROM json_each(?)) ORDER BY id",
        [&accounts],
    )?;
    let payment_count = c.query_row(
        "SELECT count(*) FROM payments WHERE user_id IN(SELECT value FROM json_each(?))",
        [&accounts],
        |r| r.get(0),
    )?;
    require(one(c,"SELECT 1 FROM account_operations WHERE user_id IN(SELECT value FROM json_each(?1)) AND result_json IS NULL
        UNION ALL SELECT 1 FROM panel_identity_renames WHERE user_id IN(SELECT value FROM json_each(?1)) AND state!='done' LIMIT 1",[&accounts])?.is_null(),PENDING)?;
    require(one(c,"SELECT 1 FROM vpn_keys k JOIN vpn_keys other ON other.server_id=k.server_id AND k.panel_email=other.panel_email COLLATE NOCASE
        WHERE k.user_id IN(SELECT value FROM json_each(?1)) AND other.user_id NOT IN(SELECT value FROM json_each(?1)) LIMIT 1",[&accounts])?.is_null(),REFUSED)?;
    if let Some(policy) = policy {
        require(one(c,"SELECT 1 FROM vpn_keys k JOIN rust_key_sync s ON s.key_id=k.id
            WHERE k.user_id IN(SELECT value FROM json_each(?1)) AND s.reset_stage!=''
            UNION ALL SELECT 1 FROM payments p LEFT JOIN payment_provider_orders r ON p.order_id=r.order_id
            WHERE p.user_id IN(SELECT value FROM json_each(?1)) AND (coalesce(p.status,'') NOT IN ('paid','cancelled','canceled','failed','refunded')
            OR (p.status='paid' AND (coalesce(p.fulfillment_status,'') NOT IN ('completed','') OR
                (p.purpose IN ('key_renewal','key_purchase','trial') AND unixepoch(p.paid_at)>?2)))
            OR r.status IN ('refund_pending','refunding','pending_refund') OR (r.status IN ('pending','processing') AND p.status!='paid')) LIMIT 1",params![accounts,policy.cutoff])?.is_null(),REFUSED)?;
    }
    Ok(Snapshot {
        accounts,
        keys,
        payment_count,
        telegram,
    })
}

fn fence(c: &Connection, snap: &Snapshot, auto: bool) -> Result<()> {
    if auto {
        // Temporary exclusion only. A failed 3x-ui check must not ban an account.
        c.execute("UPDATE users SET deletion_pending=1,auto_deletion_pending=1 WHERE id IN(SELECT value FROM json_each(?))",[&snap.accounts])?;
        return Ok(());
    }
    c.execute("UPDATE users SET is_banned=1,deletion_pending=1,auto_deletion_pending=? WHERE id IN(SELECT value FROM json_each(?))",params![auto,snap.accounts])?;
    c.execute("UPDATE account_sessions SET revoked_at=unixepoch() WHERE revoked_at IS NULL AND user_id IN(SELECT value FROM json_each(?))",[&snap.accounts])?;
    Ok(())
}
fn finish(c: &Connection, snap: &Snapshot, policy: Option<Policy>) -> Result<()> {
    let run = |sql: &str| c.execute(sql, [&snap.accounts]);
    require(one(c,"SELECT 1 FROM users WHERE id IN(SELECT value FROM json_each(?)) AND deletion_pending=0",[&snap.accounts])?.is_null(),PENDING)?;
    run("UPDATE users SET referred_by=NULL WHERE referred_by IN(SELECT value FROM json_each(?))")?;
    run("DELETE FROM account_link_requests WHERE user_id IN(SELECT value FROM json_each(?1)) OR target_user_id IN(SELECT value FROM json_each(?1))
        OR session_hash IN(SELECT token_hash FROM account_sessions WHERE user_id IN(SELECT value FROM json_each(?1)))")?;
    for table in ["account_operations", "payment_offers"] {
        run(&format!(
            "UPDATE {table} SET order_id=NULL WHERE order_id IN(SELECT order_id FROM payments WHERE user_id IN(SELECT value FROM json_each(?)))"
        ))?;
    }
    run(
        "UPDATE payments SET vpn_key_id=NULL WHERE vpn_key_id IN(SELECT id FROM vpn_keys WHERE user_id IN(SELECT value FROM json_each(?)))",
    )?;
    run(
        "DELETE FROM notification_log WHERE vpn_key_id IN(SELECT id FROM vpn_keys WHERE user_id IN(SELECT value FROM json_each(?)))",
    )?;
    run("DELETE FROM vpn_keys WHERE user_id IN(SELECT value FROM json_each(?))")?;
    if policy.is_none() {
        run(
            "DELETE FROM payment_order_terms WHERE order_id IN(SELECT order_id FROM payments WHERE user_id IN(SELECT value FROM json_each(?)))",
        )?;
        run("DELETE FROM payments WHERE user_id IN(SELECT value FROM json_each(?))")?;
        run("DELETE FROM balance_operations WHERE user_id IN(SELECT value FROM json_each(?))")?;
    } else if snap.payment_count > 0 {
        c.execute("INSERT OR IGNORE INTO users(id,is_banned,merged_into_user_id,account_name) VALUES(0,1,0,'Архив платежей')",[])?;
        run(
            "UPDATE payments SET user_id=0,success_target_json='{}',cancel_target_json='{}' WHERE user_id IN(SELECT value FROM json_each(?))",
        )?;
    }
    run(
        "DELETE FROM referral_stats WHERE referrer_id IN(SELECT value FROM json_each(?1)) OR referral_id IN(SELECT value FROM json_each(?1))",
    )?;
    run(
        "DELETE FROM extension_core_operations WHERE target_user_id IN(SELECT value FROM json_each(?))",
    )?;
    for table in [
        "account_operations",
        "payment_offers",
        "auth_challenges",
        "account_sessions",
        "account_credentials",
        "module_uploads",
        "module_webhook_bindings",
        "key_operation_log",
        "extension_scheduled_tasks",
        "promo_link_visits",
    ] {
        run(&format!(
            "DELETE FROM {table} WHERE user_id IN(SELECT value FROM json_each(?))"
        ))?;
    }
    if policy.is_some() && edition::free(c)? {
        run("DELETE FROM free_claims WHERE owner IN(SELECT value FROM json_each(?))")?;
    }
    let expected: Vec<i64> = serde_json::from_str(&snap.accounts)?;
    require(
        run("DELETE FROM users WHERE id IN(SELECT value FROM json_each(?))")? == expected.len(),
        PENDING,
    )?;
    if let Some(p) = policy {
        c.execute(
            "UPDATE account_cleanup_runs SET removed=removed+1 WHERE id=?",
            [p.run],
        )?;
    }
    Ok(())
}
async fn verify_client(panel: &Panel, k: &Value) -> Result<()> {
    let email = s(&k["panel_email"]);
    let row = panel.record(email).await?;
    if row.is_null() {
        return Ok(());
    }
    let record = Panel::client(&row);
    require(
        record["email"] == email && record["subId"] == k["sub_id"],
        REFUSED,
    )
}

async fn remove(
    app: &App,
    uid: i64,
    policy: Option<Policy>,
    confirmed: Option<String>,
) -> Result<()> {
    let _account = keys::lock(uid).lock().await;
    let admins = app.admins();
    let expected = db::run(&app.db, move |c| snapshot(c, uid, &admins, policy)).await?;
    if let Some(proof) = confirmed {
        require(proof == fingerprint(&expected), PENDING)?;
    }
    let remotes = check_remotes(app, &expected, policy).await?;
    let admins = app.admins();
    let initial = expected.clone();
    db::run(&app.db, move |c| {
        let tx = c.transaction()?;
        require(snapshot(&tx, uid, &admins, policy)? == initial, PENDING)?;
        if let Some(policy) = policy {
            require(enabled(&tx, policy)?, REFUSED)?;
        }
        fence(&tx, &initial, policy.is_some())?;
        tx.commit()?;
        Ok(())
    })
    .await?;
    let temporary = policy.is_some();
    let accounts = expected.accounts.clone();
    let result = finish_removal(app, uid, policy, expected, remotes).await;
    if temporary && result.is_err() {
        db::run(&app.db, move |c| {
            c.execute(
                "UPDATE users SET deletion_pending=0,auto_deletion_pending=0
                WHERE auto_deletion_pending=1 AND id IN(SELECT value FROM json_each(?))",
                [accounts],
            )?;
            Ok(())
        })
        .await?;
    }
    result
}
async fn finish_removal(
    app: &App,
    uid: i64,
    policy: Option<Policy>,
    expected: Snapshot,
    remotes: Vec<Value>,
) -> Result<()> {
    for k in remotes {
        let panel = keys::connect(app, &k).await?;
        if let Some(p) = policy {
            let admins = app.admins();
            let original = expected.clone();
            db::run(&app.db, move |c| {
                require(
                    enabled(c, p)? && snapshot(c, uid, &admins, policy)? == original,
                    REFUSED,
                )
            })
            .await?;
        }
        let name = s(&k["panel_email"]);
        panel.remove(name, s(&k["sub_id"])).await?;
        require(panel.record(name).await?.is_null(), "panel_unavailable")?;
    }
    let admins = app.admins();
    db::run(&app.db, move |c| {
        let tx = c.transaction()?;
        require(snapshot(&tx, uid, &admins, policy)? == expected, PENDING)?;
        finish(&tx, &expected, policy)?;
        tx.commit()?;
        Ok(())
    })
    .await
}
fn fingerprint(v: &Snapshot) -> String {
    digest(json!([v.accounts, v.keys, v.payment_count, v.telegram]).to_string())
}
pub async fn dialog(
    app: &App,
    chat: i64,
    uid: i64,
    confirm: Option<&str>,
    previous: &Value,
) -> Result<Value> {
    use telegram::{btn, page};
    require(app.admins().contains(&chat), "access_denied")?;
    let back = format!("admin_user:{uid}");
    if let Some(proof) = confirm {
        require(
            previous["confirm"] == proof && previous["uid"] == uid && !proof.is_empty(),
            REFUSED,
        )?;
        let result = remove(app, uid, None, Some(s(&previous["snapshot"]).to_owned())).await;
        return Ok(if result.is_ok() {
            page(
                "✅ Аккаунт удалён",
                vec![vec![btn("👥 Пользователи", "admin_users")]],
            )
        } else {
            page(
                "Удаление не завершено. Проверьте состояние 3x-ui и незавершённые операции. Повторите удаление из карточки пользователя.",
                vec![vec![btn("⬅️", &back)]],
            )
        });
    }
    let admins = app.admins();
    let snap = match db::run(&app.db, move |c| snapshot(c, uid, &admins, None)).await {
        Ok(v) => v,
        Err(_) => {
            return Ok(page(
                "Удаление недоступно. Проверьте права пользователя и незавершённые операции.",
                vec![vec![btn("⬅️", &back)]],
            ));
        }
    };
    let nonce = token(12);
    telegram::remember(
        app,
        chat,
        json!({"uid":uid,"confirm":nonce,"snapshot":fingerprint(&snap)}),
    )
    .await;
    let text = format!(
        "Удалить аккаунт <b>#{uid}</b> и его данные без возможности восстановления?\nПодписок — {}. Платежей — {}. Бот также удалит связанных клиентов из 3x-ui.",
        snap.keys.len(),
        snap.payment_count
    );
    Ok(page(
        &text,
        vec![
            vec![
                json!({"text":"Удалить аккаунт","style":"danger","callback_data":format!("admin_remove_ok:{uid}:{nonce}")}),
            ],
            vec![btn("Отмена", &back)],
        ],
    ))
}

pub async fn scheduled(app: &App) -> Result<()> {
    let policy=db::run(&app.db,|c|{
        if setting(c,"account_cleanup_enabled")?!="1"{return Ok(None)}
        let cutoff=now()-span(c,"account_cleanup_days",365)?;
        let interval=span(c,"account_cleanup_interval",1)?;
        let inserted=c.execute("INSERT INTO account_cleanup_runs(started_at) SELECT unixepoch() WHERE NOT EXISTS(SELECT 1 FROM account_cleanup_runs WHERE date(started_at,'unixepoch')>date(unixepoch()-?,'unixepoch'))",[interval])?;
        Ok((inserted==1).then_some(Policy{cutoff,run:c.last_insert_rowid()}))
    }).await?;
    let Some(policy) = policy else { return Ok(()) };
    let mut after = 0;
    loop {
        let batch = db::run(&app.db, move |c| {
            if !enabled(c, policy)? {
                return Ok(vec![]);
            }
            candidates(c, after, policy.cutoff, 80)
        })
        .await?;
        if batch.is_empty() {
            break;
        }
        for u in batch {
            after = n(&u["id"]);
            let result = remove(app, after, Some(policy), None).await;
            let deferred = result.as_ref().err().is_some_and(|e| {
                e.downcast_ref::<Fault>()
                    .is_some_and(|x| x.0 == REFUSED || x.0 == PENDING)
            });
            let error = result.is_err() && !deferred;
            db::run(&app.db,move|c|{
                c.execute("UPDATE account_cleanup_runs SET examined=examined+1,deferred=deferred+?,errors=errors+? WHERE id=?",params![deferred,error,policy.run])?;
                Ok(())
            }).await?;
        }
    }
    db::run(&app.db, move |c| {
        c.execute(
            "UPDATE account_cleanup_runs SET finished_at=unixepoch() WHERE id=?",
            [policy.run],
        )?;
        Ok(())
    })
    .await
}

#[test]
fn annual_cleanup_uses_subscription_events_even_after_key_removal() -> Result<()> {
    let c = db::open(Path::new(":memory:"), "ru")?;
    let uid = db::user(&c, &json!({"id":200}), "")?;
    let p = Policy {
        cutoff: now() - 365 * 86400,
        run: 1,
    };
    let allowed = |c: &Connection| snapshot(c, uid, &[], Some(p)).is_ok();
    assert_eq!(setting(&c, "account_cleanup_enabled")?, "1");
    assert!(!allowed(&c));
    c.execute(
        "UPDATE users SET created_at=datetime('now','-366 days')",
        [],
    )?;
    assert!(allowed(&c));
    c.execute(
        "INSERT INTO vpn_keys(user_id,tariff_id,created_at,panel_last_activity_at)
        VALUES(?,1,datetime('now','-366 days'),unixepoch())",
        [uid],
    )?;
    assert!(allowed(&c)); // A login and VPN traffic are not renewals.
    assert!(snapshot(&c, uid, &[200], Some(p)).is_err());
    set(&c, "wtpn_edition", "free")?;
    set(&c, &format!("free_revoked_{uid}"), "1")?;
    assert!(!allowed(&c));
    set(&c, &format!("free_revoked_{uid}"), "0")?;
    c.execute("UPDATE users SET is_banned=1", [])?;
    assert!(!allowed(&c));
    c.execute("UPDATE users SET is_banned=0", [])?;
    assert!(allowed(&c));
    c.execute("INSERT INTO key_operation_log(vpn_key_id,user_id,operation_type,source) VALUES(1,?,'renew','payment')",[uid])?;
    assert!(!allowed(&c));
    c.execute("DELETE FROM vpn_keys", [])?;
    assert!(!allowed(&c));
    c.execute(
        "UPDATE users SET last_subscription_at=unixepoch()-366*86400",
        [],
    )?;
    assert!(allowed(&c));
    c.execute("INSERT INTO vpn_keys(user_id,tariff_id) VALUES(?,1)", [uid])?;
    assert!(!allowed(&c));
    db::check(&c)
}

#[test]
fn protects_admins_and_accounts_with_money() -> Result<()> {
    let mut c = db::open(Path::new(":memory:"), "ru")?;
    let owner = db::user(&c, &json!({"id":100}), "")?;
    let other = db::user(&c, &json!({"id":101}), "")?;
    assert!(snapshot(&c, owner, &[100], None).is_err());
    let p = Policy {
        cutoff: now() - 86400,
        run: 1,
    };
    assert!(snapshot(&c, other, &[100], Some(p)).is_err());
    c.execute(
        "UPDATE users SET personal_balance=15,created_at=datetime('now','-5 days') WHERE id=?",
        [other],
    )?;
    assert!(snapshot(&c, other, &[100], Some(p)).is_err());
    c.execute("UPDATE users SET personal_balance=0 WHERE id=?", [other])?;
    let snap = snapshot(&c, other, &[100], Some(p))?;
    let tx = c.transaction()?;
    fence(&tx, &snap, true)?;
    finish(&tx, &snap, Some(p))?;
    tx.commit()?;
    assert_eq!(one(&c, "SELECT count(*) AS cnt FROM users", [])?["cnt"], 1);
    assert_eq!(one(&c, "SELECT id FROM users", [])?["id"], owner);
    db::check(&c)
}

async fn check_remotes(
    app: &App,
    expected: &Snapshot,
    policy: Option<Policy>,
) -> Result<Vec<Value>> {
    let mut remotes = vec![];
    for k in &expected.keys {
        if n(&k["server_id"]) <= 0 {
            continue;
        }
        let email = s(&k["panel_email"]).to_lowercase();
        if app.cfg.free() {
            require(
                !app.namespace.is_empty() && s(&k["panel_email"]).starts_with(&app.namespace),
                REFUSED,
            )?;
        } else if !(email.starts_with("user_") || email.starts_with("site_")) {
            require(policy.is_none(), REFUSED)?;
            continue;
        }
        require(!s(&k["sub_id"]).is_empty(), REFUSED)?;
        if policy.is_some() {
            verify_client(&keys::connect(app, k).await?, k).await?;
        }
        remotes.push(k.clone());
    }
    Ok(remotes)
}

fn span(c: &Connection, key: &str, default: i64) -> Result<i64> {
    Ok(setting(c, key)?
        .parse::<i64>()
        .ok()
        .filter(|n| (1..=3650).contains(n))
        .unwrap_or(default)
        * 86400)
}

fn enabled(c: &Connection, p: Policy) -> Result<bool> {
    Ok(setting(c, "account_cleanup_enabled")? == "1"
        && p.cutoff <= now() - span(c, "account_cleanup_days", 365)?)
}

fn candidates(c: &Connection, after: i64, cutoff: i64, limit: i64) -> Result<Vec<Value>> {
    rows(c,"SELECT id,datetime(coalesce(last_subscription_at,unixepoch(created_at)),'unixepoch') as activity
        FROM users WHERE id>? AND merged_into_user_id IS NULL AND coalesce(personal_balance,0)<=0
        AND (deletion_pending=0 OR auto_deletion_pending=1)
        AND coalesce(last_subscription_at,unixepoch(created_at))<=? ORDER BY id LIMIT ?",[after,cutoff,limit])
}

pub async fn overview(app: &App, action: &str) -> Result<Value> {
    use telegram::{btn, page};
    let mut kb = vec![vec![btn("⬅️ Назад", "admin_cleanup:open")]];
    let mut out = String::new();
    match action {
        "open" => {
            let (enabled, days, interval, total) = db::run(&app.db, |c| {
                Ok((
                    setting(c, "account_cleanup_enabled")? == "1",
                    span(c, "account_cleanup_days", 365)? / 86400,
                    span(c, "account_cleanup_interval", 1)? / 86400,
                    n(&one(
                        c,
                        "SELECT SUM(removed) AS total FROM account_cleanup_runs",
                        [],
                    )?["total"]),
                ))
            })
            .await?;
            let rules = format!(
                "Через {days} сут. без получения или продления подписки удаляются аккаунт и клиенты 3x-ui. Если подписок не было, срок идёт с регистрации. Входы и VPN-трафик срок не меняют. Правило действует и для бессрочных подписок.\n\nАдминистраторов и пользователей с положительным балансом, блокировкой или незавершёнными операциями пропускаем."
            );
            out = format!(
                "<b>Очистка аккаунтов</b>\n{}\nУдалено за всё время — {total}.\n\n{rules}",
                if enabled {
                    "Включена"
                } else {
                    "Выключена"
                }
            );
            kb = vec![
                vec![btn("Автоматическая очистка", "admin_cfg:open:4")],
                vec![
                    btn(&format!("Срок · {days} сут."), "admin_cfg:open:5"),
                    btn(&format!("Интервал · {interval} сут."), "admin_cfg:open:6"),
                ],
                vec![
                    btn("Предварительный просмотр", "admin_cleanup:preview"),
                    btn("Журнал", "admin_cleanup:journal"),
                ],
                vec![btn("⬅️ Назад", "admin_bot_settings")],
            ];
        }
        "journal" => {
            out.push_str("<b>Журнал очистки</b> · UTC\n");
            let logs=db::run(&app.db,|c| rows(c,"SELECT datetime(started_at,'unixepoch') as stamp, finished_at, examined,removed,deferred,errors FROM account_cleanup_runs ORDER BY id DESC LIMIT 15",[])).await?;
            if logs.is_empty() {
                out.push_str("\nПроверок пока не было.")
            }
            for v in logs {
                out.push_str(&format!(
                    "\n{} · {}\nПроверено {}, удалено {}, отложено {}, ошибок {}.\n",
                    s(&v["stamp"]),
                    if v["finished_at"].is_null() {
                        "без отметки завершения"
                    } else {
                        "завершено"
                    },
                    v["examined"],
                    v["removed"],
                    v["deferred"],
                    v["errors"]
                ));
            }
        }
        "preview" => {
            let (p, batch) = db::run(&app.db, |c| {
                let cutoff = now() - span(c, "account_cleanup_days", 365)?;
                Ok((Policy { cutoff, run: 0 }, candidates(c, 0, cutoff, 50)?))
            })
            .await?;
            out.push_str("<b>Предварительный просмотр</b>\nПроверяем до 50 записей и показываем до 15 кандидатов. Данные не изменены.\n");
            let mut shown = 0;
            let mut unknown = 0;
            for v in batch {
                let id = n(&v["id"]);
                let admins = app.admins();
                let snap = db::run(&app.db, move |c| snapshot(c, id, &admins, Some(p))).await;
                let check = match snap {
                    Ok(snap) => check_remotes(app, &snap, Some(p)).await,
                    Err(e) => Err(e),
                };
                match check {
                    Ok(_) => {
                        out.push_str(&format!("\nID {id} · {} UTC", s(&v["activity"])));
                        shown += 1;
                        if shown >= 15 {
                            break;
                        }
                    }
                    Err(e)
                        if e.downcast_ref::<Fault>()
                            .is_some_and(|x| x.0 == REFUSED || x.0 == PENDING) => {}
                    Err(_) => unknown += 1,
                }
            }
            if shown == 0 {
                out.push_str("\nВ выборке нет подтверждённых кандидатов.")
            }
            if unknown > 0 {
                out.push_str(&format!("\nНе удалось проверить {unknown}."));
            }
        }
        _ => bail!(Fault("invalid_request")),
    };
    Ok(page(&out, kb))
}
