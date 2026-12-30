//! User directory and broadcast audiences have distinct "inactive" semantics.
use crate::*;
use telegram::{btn, page, remember, translate};

const KEYS: [&str; 5] = ["active", "inactive", "never_paid", "expired", "used_trial"];
const ACTIVE: &str = "EXISTS(SELECT 1 FROM vpn_keys k WHERE k.user_id=u.id AND (k.expires_at>CURRENT_TIMESTAMP OR k.expires_at IS NULL))";
const NEVER_PAID:&str="NOT EXISTS(SELECT 1 FROM payments p WHERE p.user_id=u.id AND p.status='paid'
    AND coalesce(nullif(p.purpose,''),'historical_key_payment') IN ('historical_key_payment','key_purchase','key_renewal')
    AND coalesce(p.payment_type,'') NOT IN ('trial','promo_free','demo') AND coalesce(p.is_promo_free,0)=0)";
fn predicate(mask: u16, mail: bool) -> Result<String> {
    require(mask < if mail { 32 } else { 512 }, "invalid_request")?;
    let mut sql = "u.merged_into_user_id IS NULL".to_string();
    if mail {
        sql.push_str(" AND u.is_banned=0 AND u.deletion_pending=0 AND u.is_bot_blocked=0 AND u.telegram_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM telegram_preferences e WHERE e.user_id=u.id AND e.telegram=0)");
    }
    for (i,test) in [
        ACTIVE.to_owned(),
        if mail {format!("NOT {ACTIVE}")}else{"NOT EXISTS(SELECT 1 FROM vpn_keys k WHERE k.user_id=u.id)".to_owned()},
        NEVER_PAID.into(),
        format!("EXISTS(SELECT 1 FROM vpn_keys k WHERE k.user_id=u.id AND k.expires_at<=CURRENT_TIMESTAMP) AND NOT {ACTIVE}"),
        "u.used_trial=1".into(),"u.is_banned=1".into(),"u.telegram_id IS NOT NULL".into(),
        "EXISTS(SELECT 1 FROM account_credentials ac WHERE ac.user_id=u.id)".into(),"u.is_bot_blocked=1".into()
    ].into_iter().enumerate(){
        if mask&(1<<i)!=0 {sql.push_str(&format!(" AND ({test})"));}
    }
    Ok(sql)
}
fn count(c: &Connection, sql: &str) -> Result<i64> {
    Ok(c.query_row(
        &format!("SELECT count(*) FROM users u WHERE {sql}"),
        [],
        |r| r.get(0),
    )?)
}
fn labels(app: &App, mail: bool, mask: u16) -> Vec<Vec<Value>> {
    let action = if mail {
        "admin_audience"
    } else {
        "admin_filters"
    };
    let mut options = vec![];
    for i in 0..if mail { 5 } else { 9 } {
        if app.cfg.free() && matches!(i, 2 | 4) {
            continue;
        }
        let label = match (mail, i) {
            (true, 1) => translate(app, "broadcast_audience.module.1"),
            (true, 4) => translate(app, "broadcast_audience.module.2"),
            _ => translate(app, &format!("admin_user_filters.module.{}", i + 1)),
        };
        let mark = if mask & (1 << i) == 0 { "⬜" } else { "✅" };
        options.push(btn(
            &format!("{mark} {label}"),
            &format!("{action}:{}", mask ^ (1 << i)),
        ));
    }
    let mut kb: Vec<_> = options
        .chunks(if mail { 1 } else { 2 })
        .map(|pair| pair.to_vec())
        .collect();
    kb.push(vec![btn("Сбросить фильтры", &format!("{action}:0"))]);
    kb
}
pub fn directory(
    app: &App,
    c: &Connection,
    filters: bool,
    mask: u16,
    offset: i64,
) -> Result<(String, Vec<Vec<Value>>)> {
    let sql = predicate(mask, false)?;
    let total = count(c, &sql)?;
    let heading = format!(
        "{} · {total}",
        translate(app, "admin_misc.admin_main_menu_kb.3")
    );
    if filters {
        let mut kb = labels(app, false, mask);
        kb.push(vec![btn(
            &format!("Показать ({total})"),
            &format!("admin_users:0:{mask}"),
        )]);
        return Ok((heading, kb));
    }
    let mut kb = vec![vec![btn(
        &format!("Фильтры · {}", mask.count_ones()),
        &format!("admin_filters:{mask}"),
    )]];
    const PAGE_SIZE: i64 = 8;
    let offset = offset.clamp(0, total.saturating_sub(1).max(0));
    for u in rows(
        c,
        &format!(
            "SELECT id,telegram_id,username,account_name FROM users u WHERE {sql} ORDER BY id DESC LIMIT {PAGE_SIZE} OFFSET ?"
        ),
        [offset],
    )? {
        let label = format!(
            "#{} · {} · {}",
            u["id"],
            u["telegram_id"]
                .as_i64()
                .map(|v| v.to_string())
                .unwrap_or_else(|| "Web".into()),
            u["username"].as_str().unwrap_or(s(&u["account_name"]))
        );
        kb.push(vec![btn(
            &label,
            &format!("admin_user:{}:{offset}:{mask}", u["id"]),
        )]);
    }
    let mut pager = vec![];
    if offset > 0 {
        pager.push(btn(
            "◀️",
            &format!("admin_users:{}:{mask}", (offset - PAGE_SIZE).max(0)),
        ));
    }
    if offset + PAGE_SIZE < total {
        pager.push(btn(
            "▶️",
            &format!("admin_users:{}:{mask}", offset + PAGE_SIZE),
        ));
    }
    if !pager.is_empty() {
        kb.push(pager);
    }
    Ok((heading, kb))
}
fn parse_filter(raw: &str) -> Result<u16> {
    if matches!(raw, "" | "all") {
        return Ok(0);
    }
    let selected = if KEYS.contains(&raw) {
        vec![raw.to_string()]
    } else {
        serde_json::from_str::<Vec<String>>(raw)?
    };
    let mut mask = 0;
    for item in selected {
        mask |= 1
            << KEYS
                .iter()
                .position(|s| s == &item)
                .ok_or(Fault("invalid_request"))?;
    }
    Ok(mask)
}
fn selected(mask: u16) -> String {
    json!(
        KEYS.iter()
            .enumerate()
            .filter_map(|(i, k)| (mask & (1 << i) != 0).then_some(k))
            .collect::<Vec<_>>()
    )
    .to_string()
}
fn targets(c: &Connection, chat: i64, mask: u16) -> Result<i64> {
    let sql = predicate(mask, true)?;
    c.execute_batch("CREATE TEMP TABLE IF NOT EXISTS rust_recipients(admin INTEGER, uid INTEGER, tg INTEGER, PRIMARY KEY(admin,uid)) WITHOUT ROWID")?;
    c.execute("DELETE FROM rust_recipients WHERE admin=?", [chat])?;
    c.execute(
        &format!(
            "INSERT INTO rust_recipients SELECT ?,u.id,u.telegram_id FROM users u WHERE {sql}"
        ),
        [chat],
    )?;
    Ok(c.changes() as i64)
}
async fn run(app: App, chat: i64, material: Value, mask: u16, nonce: String) -> Result<()> {
    let master = broadcast::prepare(&app, chat, &material, &nonce).await?;
    let mut stopped = false;
    let sql = predicate(mask, true)?;
    let mut sent = 0;
    let mut failed = 0;
    let mut last = 0;
    'sending: loop {
        let query=format!("SELECT a.uid,a.tg FROM rust_recipients a JOIN users u ON u.id=a.uid AND u.telegram_id=a.tg
            WHERE a.admin=? AND a.uid>? AND {sql} ORDER BY a.uid LIMIT 100");
        let users = db::run(&app.db, move |c| rows(c, &query, [chat, last])).await?;
        if users.is_empty() {
            break;
        }
        for user in users {
            last = n(&user["uid"]);
            let tg = n(&user["tg"]);
            let condition = predicate(mask, true)?;
            let eligible=db::run(&app.db,move|c| {
                let v=one(c, &format!("SELECT stopped, EXISTS(SELECT 1 FROM users u WHERE u.id=? AND u.telegram_id=? AND {condition}) AS eligible FROM rust_sending WHERE admin=?"),[last,tg,chat])?;
                Ok((v.is_null() || n(&v["stopped"])!=0, n(&v["eligible"])!=0))
            }).await?;
            if eligible.0 {
                stopped = true;
                break 'sending;
            }
            if !eligible.1 {
                continue;
            }
            match broadcast::send(&app, tg, chat, &material, master).await {
                Ok(_) => sent += 1,
                Err(e) => {
                    failed += 1;
                    if e.downcast_ref::<Fault>()
                        .is_some_and(|v| v.0 == "bot_blocked")
                    {
                        db::run(&app.db, move |c| {
                            c.execute(
                                "UPDATE users SET is_bot_blocked=1 WHERE id=? AND telegram_id=?",
                                [last, tg],
                            )?;
                            Ok(())
                        })
                        .await?;
                    }
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(54)).await;
        }
    }
    let mut report = if stopped {
        "🛑 Рассылка остановлена.".to_string()
    } else {
        "📢 Рассылка завершена.".to_string()
    };
    let mut kb = vec![];
    if master > 0 {
        if material["delivery_mode"] == "preserve" {
            report.push_str(" Закрыть голосование может автор исходного опроса.");
        } else {
            kb.push(vec![btn(
                "Закрыть опрос",
                &format!("admin_mail_close:{nonce}"),
            )]);
        }
    }
    kb.push(vec![btn("Назад", "admin_marketing")]);
    telegram::deliver(
        &app,
        chat,
        0,
        page(
            &format!("{report}\nДоставлено {sent}. Ошибок {failed}."),
            kb,
        ),
    )
    .await
}

pub async fn handle(
    app: &App,
    chat: i64,
    args: &[&str],
    msg: &Value,
    previous: &Value,
) -> Result<Value> {
    let back = vec![btn("⬅️ Назад", "admin_marketing")];
    let arg = args.get(1).copied().unwrap_or("");
    let action = args[0];
    if matches!(action, "admin_mail_stop" | "admin_mail_close") {
        return broadcast::control(app, action, arg).await;
    }
    if action == "admin_send" {
        require(
            !arg.is_empty() && previous["nonce"] == arg && previous["material"].is_object(),
            "access_denied",
        )?;
        let mask = u16::try_from(n(&previous["mask"]))?;
        let total = n(&previous["total"]);
        let material = previous["material"].clone();
        let nonce = arg.to_owned();
        let task = nonce.clone();
        db::run(&app.db, move |c| {
            let tx = c.transaction()?;
            require(broadcast::active(&tx)?.is_empty(), "operation_pending")?;
            tx.execute(
                "INSERT INTO rust_sending(admin,nonce) VALUES(?,?)",
                params![chat, task],
            )?;
            require(
                total > 0 && targets(&tx, chat, mask)? == total,
                "action_unavailable",
            )?;
            tx.commit()?;
            Ok(())
        })
        .await?;
        let app = app.clone();
        tokio::spawn(async move {
            if run(app.clone(), chat, material, mask, nonce).await.is_err() {
                tracing::warn!("broadcast interrupted");
                let _ = telegram::deliver(
                    &app,
                    chat,
                    0,
                    page(
                        "Рассылка прервана. Проверьте доступность исходного сообщения и Telegram.",
                        vec![vec![btn("К рассылкам", "admin_broadcast")]],
                    ),
                )
                .await;
            }
            let _ = db::run(&app.db, move |c| {
                c.execute("DELETE FROM rust_recipients WHERE admin=?", [chat])?;
                c.execute("DELETE FROM rust_sending WHERE admin=?", [chat])?;
                Ok(())
            })
            .await;
        });
        return Ok(page(
            "📢 Рассылка запущена",
            vec![vec![broadcast::stop_button(arg)], back],
        ));
    }
    let mask = match action {
        "admin_broadcast" => {
            db::run(&app.db, |c| parse_filter(&setting(c, "broadcast_filter")?)).await?
        }
        "admin_preview" => {
            require(previous["next"] == "admin_preview", "access_denied")?;
            u16::try_from(n(&previous["mask"]))?
        }
        "admin_mail_poll" => u16::try_from(n(&previous["mask"]))?,
        "admin_audience" | "admin_compose" | "admin_mail_saved" => arg.parse::<u16>()?,
        _ => bail!(Fault("invalid_request")),
    };
    let sql = predicate(mask, true)?;
    let total = db::run(&app.db, move |c| count(c, &sql)).await?;
    let desc = format!(
        "📢 Получателей {total}. {}",
        if mask == 0 {
            "Выбраны все доступные пользователи Telegram."
        } else {
            "Применяются все отмеченные условия."
        }
    );
    if action == "admin_compose" {
        require(total > 0, "action_unavailable")?;
        db::run(&app.db, move |c| {
            let tx = c.transaction()?;
            set(&tx, "broadcast_filter", &selected(mask))?;
            let revision = setting(&tx, "broadcast_config_revision")?
                .parse::<u64>()
                .unwrap_or(0);
            set(
                &tx,
                "broadcast_config_revision",
                &revision.saturating_add(1).to_string(),
            )?;
            tx.execute(
                "DELETE FROM settings WHERE key LIKE 'broadcast_confirm:%'",
                [],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await?;
        remember(app, chat, json!({"next":"admin_preview","mask":mask})).await;
        return Ok(page(
            &format!("{desc}\nОтправьте сообщение для предварительного просмотра."),
            vec![back],
        ));
    }
    if matches!(
        action,
        "admin_preview" | "admin_mail_poll" | "admin_mail_saved"
    ) {
        return broadcast::preview(app, chat, args, msg, previous, mask, total).await;
    }
    let mut kb = labels(app, true, mask);
    let (active, saved) = db::run(&app.db, |c| {
        Ok((broadcast::active(c)?, !broadcast::saved(c)?.is_null()))
    })
    .await?;
    if !active.is_empty() {
        kb.push(vec![broadcast::stop_button(&active)]);
    } else if total > 0 {
        if saved {
            kb.push(vec![btn(
                "Посмотреть сохранённое сообщение",
                &format!("admin_mail_saved:{mask}"),
            )]);
        }
        kb.push(vec![btn(
            "Создать сообщение",
            &format!("admin_compose:{mask}"),
        )]);
    }
    kb.push(back);
    Ok(page(&desc, kb))
}

#[test]
fn filters_match_the_bot() -> Result<()> {
    let c = db::open(Path::new(":memory:"), "ru")?;
    for id in 1..=5 {
        let uid = db::user(&c, &json!({"id":id}), "")?;
        if id != 1 {
            c.execute(
                "INSERT INTO vpn_keys(user_id,tariff_id,expires_at) VALUES(?,1,datetime('now',?))",
                params![uid, if id == 2 { "-1 day" } else { "+1 day" }],
            )?;
        }
    }
    c.execute(
        "UPDATE users SET used_trial=1 WHERE telegram_id IN (2,3)",
        [],
    )?;
    c.execute("UPDATE users SET is_banned=1 WHERE telegram_id=4", [])?;
    c.execute("UPDATE users SET is_bot_blocked=1 WHERE telegram_id=5", [])?;
    for (mail, mask, want) in [
        (true, 0, 3),
        (true, 2, 2),
        (false, 2, 1),
        (true, 17, 1),
        (true, 18, 1),
        (true, 3, 0),
        (true, 8, 1),
        (false, 32, 1),
        (false, 256, 1),
        (false, 128, 0),
        (true, 4, 3),
    ] {
        assert_eq!(count(&c, &predicate(mask, mail)?)?, want);
    }
    assert_eq!(targets(&c, 5, 17)?, 1);
    assert_eq!(
        one(&c, "SELECT tg FROM rust_recipients WHERE admin=5", [])?["tg"],
        3
    );
    assert!(parse_filter("[\"wrong\"]").is_err());
    assert!(predicate(32, true).is_err());
    for i in 0..32 {
        assert_eq!(parse_filter(&selected(i))?, i);
    }
    Ok(())
}
