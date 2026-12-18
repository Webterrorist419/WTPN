use super::*;
use rust_decimal::{Decimal, RoundingStrategy};
use std::fs;
const BAD: &str = "action_unavailable";
const BACK: &str = "admin_rates";
const QUOTES: [&str; 10] = [
    "USDT", "XTR", "AED", "SAR", "QAR", "EGP", "BHD", "KWD", "OMR", "JOD",
];

fn positive(raw: &str) -> Result<Decimal> {
    let rate = raw.trim().replace(',', ".").parse::<Decimal>()?;
    require(rate > Decimal::ZERO, BAD)?;
    Ok(rate)
}
fn reciprocal(rate: Decimal) -> Result<Decimal> {
    Decimal::ONE
        .checked_div(rate)
        .filter(|v| *v > Decimal::ZERO)
        .ok_or_else(|| Fault(BAD).into())
}
fn converted(v: i64, rate: Decimal) -> Result<i64> {
    let value = Decimal::from(v).checked_div(rate).ok_or(Fault(BAD))?;
    Ok(i64::try_from(value.round_dp_with_strategy(
        0,
        RoundingStrategy::MidpointAwayFromZero,
    ))?)
}
fn pair(before: i64, after: i64, base: &str, target: &str) -> String {
    format!(
        "{} {base} → {} {target}",
        payment::amount(before, base),
        payment::amount(after, target)
    )
}
fn rates(c: &Connection, app: &App) -> Result<Value> {
    let base = setting(c, "base_currency")?;
    let target = if base == "RUB" { "USD" } else { "RUB" };
    let mut text = format!("💱 <b>Валюта и курсы</b>\n\nБазовая валюта — <b>{base}</b>\n");
    let mut kb = vec![];
    for code in ["USDT", "XTR", target]
        .into_iter()
        .chain(QUOTES[2..].iter().copied())
    {
        let row = one(
            c,
            "SELECT units_per_base FROM currency_rates WHERE base_currency=? AND target_currency=?",
            params![base, code],
        )?;
        let val = row["units_per_base"].as_str().unwrap_or("не настроен");
        text.push_str(&format!("\n1 {base} → {} {code}", html(val)));
        let label = match code {
            "USDT" => "🪙 Изменить курс USDT",
            "XTR" => "⭐ Изменить курс Stars",
            "USD" => "💵 Изменить курс USD",
            "RUB" => "₽ Изменить курс RUB",
            _ => continue,
        };
        kb.push(line(label, &format!("admin_payment_rate_edit:{code}")));
    }
    for chunk in QUOTES[2..].chunks(4) {
        kb.push(
            chunk
                .iter()
                .map(|code| btn(code, &format!("admin_payment_rate_edit:{code}")))
                .collect(),
        );
    }
    kb.push(line("Другой курс", "admin_rate_edit"));
    kb.push(line(
        &format!("💵 Сменить базовую валюту на {target}"),
        &format!("admin_base_currency_select:{target}"),
    ));
    text.push_str("\n\nИзменение отдельного курса действует только на новые счета.");
    Ok(menu(app, &text, kb, "admin_payments"))
}

struct Preview {
    text: String,
    stamp: String,
    crypto: Vec<Value>,
    blocked: bool,
}
fn pending(c: &Connection) -> Result<Vec<Value>> {
    rows(c,"SELECT p.user_id,p.order_id,p.payment_type,p.provider_confirmed_at,p.balance_deduct_minor,p.origin_extension_id,
 po.provider_payment_id,po.status AS provider_status,e.status AS creating
 FROM payments p LEFT JOIN payment_provider_orders po ON po.order_id=p.order_id
 LEFT JOIN payment_effects e ON e.order_id=p.order_id AND e.effect_name='rust_invoice_create'
 WHERE p.status='pending' AND p.intent_version=1 ORDER BY p.id",[])
}
fn blocked(p: &Value) -> bool {
    !p["provider_confirmed_at"].is_null()
        || p["provider_status"] == "succeeded"
        || p["creating"] == "started"
        || !p["origin_extension_id"].is_null()
}
fn snapshot(c: &Connection) -> Result<String> {
    let mut data = String::new();
    for query in [
        "SELECT id,name,price_minor FROM tariffs ORDER BY id",
        "SELECT id,personal_balance FROM users WHERE personal_balance<>0 ORDER BY id",
        "SELECT id,total_reward_minor FROM referral_stats ORDER BY id",
        "SELECT * FROM currency_rates ORDER BY base_currency,target_currency",
        "SELECT key,value FROM settings WHERE key IN ('base_currency','addon_device_price','addon_traffic_price') ORDER BY key",
        "SELECT max(id) FROM base_currency_switches",
    ] {
        data.push_str(&digest(serde_json::to_vec(&rows(c, query, [])?)?));
    }
    data.push_str(&digest(serde_json::to_vec(&pending(c)?)?));
    Ok(digest(data))
}
fn preview(c: &mut Connection, source: &str, target: &str, rate: Decimal) -> Result<Preview> {
    let tx = c.transaction()?;
    require(setting(&tx, "base_currency")? == source, BAD)?;
    let orders = pending(&tx)?;
    let stamp = snapshot(&tx)?;
    let count = orders.iter().filter(|p| blocked(p)).count();
    if count > 0 {
        return Ok(Preview {
            text: format!(
                "⚠️ Переход заблокирован. Незавершённых платежей — {count}. Дождитесь обработки подтверждённых и создаваемых счетов и завершите операции расширений."
            ),
            blocked: true,
            crypto: vec![],
            stamp,
        });
    }
    let crypto = orders
        .iter()
        .filter(|p| p["payment_type"] == "cryptobot" && !p["provider_payment_id"].is_null())
        .cloned()
        .collect();
    // Run exactly the same conversion under rollback, including returning held balance.
    let text = apply(&tx, source, target, rate, &orders, None)?;
    tx.rollback()?;
    Ok(Preview {
        text,
        stamp,
        crypto,
        blocked: false,
    })
}

fn apply(
    c: &Connection,
    source: &str,
    target: &str,
    rate: Decimal,
    orders: &[Value],
    audit: Option<(i64, &str)>,
) -> Result<String> {
    require(
        matches!((source, target), ("RUB", "USD") | ("USD", "RUB"))
            && setting(c, "base_currency")? == source
            && rate > Decimal::ZERO
            && rate <= Decimal::from(1000000)
            && !orders.iter().any(blocked),
        BAD,
    )?;
    let mut text = format!(
        "💵 <b>Переход {source} → {target}</b>\n1 {target} = {rate} {source}\n\n<b>Тарифы</b>"
    );
    c.execute("UPDATE payments SET cancellation_source='local' WHERE intent_version=1 AND status='canceled' AND cancellation_source='provider'",[])?;
    for p in orders {
        let id = s(&p["order_id"]);
        payment::cancel_in(c, n(&p["user_id"]), id)?;
        c.execute("UPDATE payment_provider_orders SET status='canceled',updated_at=CURRENT_TIMESTAMP WHERE order_id=?",[id])?;
        c.execute("UPDATE payment_auto_checks SET state='canceled',next_check_at=NULL,updated_at=CURRENT_TIMESTAMP WHERE order_id=?",[id])?;
    }
    let tariffs = rows(
        c,
        "SELECT id,name,price_minor FROM tariffs ORDER BY display_order,id",
        [],
    )?;
    for (i, t) in tariffs.iter().enumerate() {
        let old = n(&t["price_minor"]);
        let new = converted(old, rate)?;
        c.execute(
            "UPDATE tariffs SET price_minor=? WHERE id=?",
            [new, n(&t["id"])],
        )?;
        if i < 12 {
            text.push_str(&format!(
                "\n• {} — {}",
                html(&s(&t["name"]).chars().take(32).collect::<String>()),
                pair(old, new, source, target)
            ));
        }
    }
    if tariffs.len() > 12 {
        text.push_str(&format!("\nЕщё тарифов — {}", tariffs.len() - 12));
    }
    for (key, label) in [
        ("addon_device_price", "Устройство"),
        ("addon_traffic_price", "Трафик"),
    ] {
        let raw = setting(c, key)?;
        if raw.is_empty() || raw.parse::<Decimal>().is_ok_and(|v| v.is_zero()) {
            continue;
        }
        let old = payment::parse_amount(&raw, source).ok_or(Fault(BAD))?;
        let new = converted(old, rate)?;
        set(c, key, &payment::amount(new, target))?;
        text.push_str(&format!("\n{label} — {}", pair(old, new, source, target)));
    }
    let mut counts = [0i64; 2];
    for (i,(label,query,update)) in [
 ("Балансы","SELECT id,personal_balance AS amount FROM users WHERE personal_balance<>0","UPDATE users SET personal_balance=?1 WHERE id=?2"),
 ("Реферальные начисления","SELECT id,total_reward_minor AS amount FROM referral_stats","UPDATE referral_stats SET total_reward_minor=?1,total_reward_cents=?1,reward_currency=?3 WHERE id=?2")
 ].into_iter().enumerate(){
 let mut before=0i64;let mut after=0i64;
 for r in rows(c,query,[])?{
 let old=n(&r["amount"]);let new=converted(old,rate)?;
 before=before.checked_add(old).ok_or(Fault(BAD))?;after=after.checked_add(new).ok_or(Fault(BAD))?;
 if i==0{c.execute(update,[new,n(&r["id"])])?;}else{c.execute(update,params![new,n(&r["id"]),target])?;}
 counts[i]+=1;
 }
 text.push_str(&format!("\n\n{label} — {}",pair(before,after,source,target)));
 }
    let quotes = rows(
        c,
        "SELECT target_currency,units_per_base FROM currency_rates WHERE base_currency=?",
        [source],
    )?;
    set(c, "base_currency", target)?;
    finance::rate(c, &format!("{source} {rate}"))?;
    for q in quotes {
        let code = s(&q["target_currency"]);
        if code == target || code == source {
            continue;
        }
        let value = positive(s(&q["units_per_base"]))?
            .checked_mul(rate)
            .ok_or(Fault(BAD))?;
        finance::rate(c, &format!("{code} {value}"))?;
    }
    if let Some((admin, path)) = audit {
        c.execute("INSERT INTO base_currency_switches(from_currency,to_currency,to_units_per_from,admin_telegram_id,backup_path,converted_tariffs,converted_balances,converted_referral_rows,canceled_intents) VALUES(?,?,?,?,?,?,?,?,?)",params![source,target,reciprocal(rate)?.normalize().to_string(),admin,path,tariffs.len() as i64,counts[0],counts[1],orders.len() as i64])?;
        text = format!(
            "✅ Базовая валюта — {target}\nТарифов — {}\nБалансов — {}\nРеферальных записей — {}\nОтменено счетов — {}\nКопия базы — <code>{}</code>",
            tariffs.len(),
            counts[0],
            counts[1],
            orders.len(),
            html(path)
        );
    } else {
        text.push_str(&format!("\n\nНеоплаченные счета будут отменены — {}.\nПеред сменой бот создаст копию базы. Суммы округляются до копеек или центов.",orders.len()));
    }
    Ok(text)
}
fn commit(
    c: &mut Connection,
    chat: i64,
    source: &str,
    target: &str,
    rate: Decimal,
    stamp: &str,
) -> Result<String> {
    require(snapshot(c)? == stamp, BAD)?;
    let root = Path::new("data/backups");
    fs::create_dir_all(root)?;
    require(root.symlink_metadata()?.is_dir(), BAD)?;
    let file = root.join(format!("currency_{}.db", token(16)));
    let mut opts = fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    drop(opts.open(&file)?);
    c.backup("main", &file, None)?;
    let check = Connection::open_with_flags(&file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db::check(&check)?;
    require(snapshot(&check)? == stamp, BAD)?;
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    require(snapshot(&tx)? == stamp, BAD)?;
    let result = apply(
        &tx,
        source,
        target,
        rate,
        &pending(&tx)?,
        Some((chat, file.to_str().ok_or(Fault(BAD))?)),
    )?;
    tx.commit()?;
    Ok(result)
}
async fn show_rates(app: &App) -> Result<Value> {
    let owned = app.clone();
    db::run(&app.db, move |c| rates(c, &owned)).await
}
pub(super) async fn handle(
    app: &App,
    chat: i64,
    cmd: &str,
    msg: &Value,
    prev: Value,
) -> Result<Value> {
    let args = cmd.split(':').collect::<Vec<_>>();
    let base = db::run(&app.db, |c| setting(c, "base_currency")).await?;
    let other = if base == "RUB" { "USD" } else { "RUB" };
    let back = |text: &str| menu(app, text, vec![], BACK);
    match args.as_slice() {
        ["admin_base_currency_select" | "admin_payment_rate_edit", to] => {
            let switch = args[0] == "admin_base_currency_select";
            require(*to == other || !switch && QUOTES.contains(to), BAD)?;
            let hint = if switch {
                format!(
                    "💵 <b>Переход {base} → {to}</b>\n\nВведите, сколько {base} стоит 1 {to}.\n\nПеред применением бот покажет предварительный расчёт."
                )
            } else {
                format!("💱 <b>Курс {to}</b>\nВведите, сколько {to} приходится на 1 {base}.")
            };
            remember(app,chat,json!({"next":"admin_currency_input","from":base,"to":to,"switch":switch,"hint":hint})).await;
            Ok(back(&hint))
        }
        ["admin_currency_input"] => {
            require(prev["next"] == cmd && prev["from"] == base, BAD)?;
            let switch = prev["switch"] == true;
            let target = s(&prev["to"]).to_string();
            let Some(rate) = positive(s(&msg["text"]))
                .ok()
                .filter(|v| !switch || *v <= Decimal::from(1000000))
            else {
                let text = format!(
                    "⚠️ Введите положительное число{}.\n\n{}",
                    if switch { " до 1 000 000" } else { "" },
                    s(&prev["hint"])
                );
                remember(app, chat, prev).await;
                return Ok(back(&text));
            };
            if !switch {
                db::run(&app.db, move |c| {
                    let tx = c.transaction()?;
                    require(setting(&tx, "base_currency")? == base, BAD)?;
                    finance::rate(&tx, &format!("{target} {rate}"))?;
                    tx.commit()?;
                    Ok(())
                })
                .await?;
                return show_rates(app).await;
            }
            let from = base.clone();
            let p = db::run(&app.db, move |c| preview(c, &from, other, rate)).await;
            let Ok(p) = p else {
                remember(app, chat, prev).await;
                return Ok(back(
                    "Не удалось пересчитать суммы. Проверьте курс и введите его заново.",
                ));
            };
            if p.blocked {
                return Ok(back(&p.text));
            }
            let confirm = format!("admin_base_currency_confirm:{}", token(10));
            remember(
                app,
                chat,
                json!({"confirm":confirm,"from":base,"rate":rate.to_string(),"stamp":p.stamp}),
            )
            .await;
            Ok(menu(
                app,
                &p.text,
                vec![line(
                    &format!("✅ Подтвердить переход на {other}"),
                    &confirm,
                )],
                BACK,
            ))
        }
        ["admin_base_currency_confirm", _] => {
            require(prev["confirm"] == cmd && prev["from"] == base, BAD)?;
            let rate = positive(s(&prev["rate"]))?;
            let stamp = s(&prev["stamp"]).to_string();
            static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
            let _guard = LOCK.lock().await;
            let from = base.clone();
            let p = db::run(&app.db, move |c| preview(c, &from, other, rate)).await?;
            if p.blocked || stamp != p.stamp {
                return Ok(back("Данные изменились. Откройте расчёт заново."));
            }
            for order in p.crypto {
                let uid = n(&order["user_id"]);
                let v = payment::fetch(app, uid, s(&order["order_id"])).await?;
                if v["status"] != "pending"
                    || v["provider_payment_id"] != order["provider_payment_id"]
                    || gateway::cancel(app, uid, &v).await.is_err()
                {
                    return Ok(back(
                        "Не удалось подтвердить отмену счёта Crypto Pay. Валюта не изменена.",
                    ));
                }
            }
            let result = db::run(&app.db, move |c| {
                commit(c, chat, &base, other, rate, &stamp)
            })
            .await;
            match result {
                Ok(text) => {
                    // Discard drafts for amounts entered in the previous currency.
                    app.dialogs.lock().await.retain(|_, (_, v)| {
                        let next = s(&v["next"]);
                        !(matches!(
                            next,
                            "topup_amount"
                                | "admin_currency_input"
                                | "admin_cfg:save:30"
                                | "admin_cfg:save:32"
                        ) || next.starts_with("admin_amount:")
                            || next.starts_with("admin_tariffprice:")
                            || matches!(
                                s(&v["form"]["target"]),
                                "admin_newtariff" | "admin_rate_save"
                            ))
                    });
                    Ok(back(&text))
                }
                Err(_) => Ok(back(
                    "Валюта не изменена. Проверьте данные платежей и возможность создания копии базы, затем повторите расчёт.",
                )),
            }
        }
        _ => show_rates(app).await,
    }
}
