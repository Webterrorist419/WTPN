//! Durable Telegram outbox. Sending a confirmation never repeats settlement.
use crate::*;
pub fn referred(c: &Connection, uid: i64) -> Result<()> {
    if setting(c, "referral_enabled")? != "1"
        || setting(c, "referral_new_ref_notifications_enabled")? != "1"
    {
        return Ok(());
    }
    let mut origin = uid;
    let mut visited = std::collections::BTreeSet::from([uid]);
    for level in 1..=3 {
        origin = n(&one(c, "SELECT referred_by FROM users WHERE id=?", [origin])?["referred_by"]);
        if origin == 0 || !visited.insert(origin) {
            break;
        }
        if included(c, level)? {
            c.execute("INSERT OR IGNORE INTO rust_notices(id,recipient,subject,kind,level) VALUES(?,?,?,'referral',?)",
                params![format!("ref:{uid}:{level}"),origin,uid,level])?;
        }
    }
    Ok(())
}
fn included(c: &Connection, level: i64) -> Result<bool> {
    let values = setting(c, "referral_notification_levels")?
        .split(',')
        .map(|x| x.trim().parse::<i64>().unwrap_or_default())
        .collect::<Vec<_>>();
    Ok(if values.iter().all(|n| (1..=3).contains(n)) {
        values.contains(&level)
    } else {
        level == 1
    })
}
pub fn paid(c: &Connection, v: &Value) -> Result<()> {
    let id = s(&v["order_id"]);
    let uid = n(&v["user_id"]);
    if v["terms_source"] == "telegram" && !s(&v["payment_type"]).is_empty() {
        c.execute("INSERT OR IGNORE INTO rust_notices(id,recipient,subject,kind,order_id,next_at) VALUES(?,?,?,'paid',?,unixepoch()+60)",params![format!("order:{id}"),uid,uid,id])?;
    }
    if setting(c, "referral_purchase_notifications_enabled")? == "1"
        && setting(c, "referral_enabled")? == "1"
    {
        for effect in rows(
            c,
            "SELECT * FROM payment_referral_effects WHERE order_id=?",
            [id],
        )? {
            let level = n(&effect["level"]);
            if included(c, level)? {
                c.execute("INSERT OR IGNORE INTO rust_notices(id,recipient,subject,kind,order_id,level) VALUES(?,?,?,'reward',?,?)",params![format!("reward:{id}:{level}"),n(&effect["referrer_id"]),uid,id,level])?;
            }
        }
    }
    Ok(())
}
pub fn coupon(c: &Connection, uid: i64, order: &str) -> Result<String> {
    let promo = one(
        c,
        "SELECT code,discount_percent FROM promo_codes WHERE issued_to_user_id=? AND source=? AND is_active=1 AND usage_count=0 AND (expires_at IS NULL OR datetime(expires_at)>CURRENT_TIMESTAMP)",
        params![uid, format!("auto_payment:{order}")],
    )?;
    if promo.is_null() {
        return Ok(String::new());
    }
    let raw = one(
        c,
        "SELECT coalesce(text_custom,text_default) AS text FROM user_ui_texts WHERE text_key='promo.auto_coupon'",
        [],
    )?;
    let template = s(&raw["text"]);
    let template = if template.is_empty() {
        let lang = setting(c, "installation_language")?;
        s(&db::seed(&lang, false)?["ui.promo.auto_coupon"]).to_string()
    } else {
        template.to_owned()
    };
    Ok(template
        .replace("%promo_code%", &html(s(&promo["code"])))
        .replace("%discount_percent%", &promo["discount_percent"].to_string()))
}
fn referral_text(c: &Connection, item: &Value) -> Result<String> {
    let signup = item["kind"] == "referral";
    let level = n(&item["level"]);
    let label = if signup { "new_ref" } else { "purchase" };
    if setting(c, "referral_enabled")? != "1"
        || setting(c, &format!("referral_{label}_notifications_enabled"))? != "1"
        || !included(c, level)?
    {
        return Ok(String::new());
    }
    let mut text = setting(c, &format!("referral_{label}_notification_text"))?;
    let uid = n(&item["subject"]);
    let user = one(
        c,
        "SELECT username,first_name,account_name FROM users WHERE id=?",
        [uid],
    )?;
    let first = html(
        user["first_name"]
            .as_str()
            .unwrap_or(s(&user["account_name"])),
    );
    let name = if s(&user["username"]).is_empty() {
        "—".to_string()
    } else {
        format!("@{}", html(s(&user["username"])))
    };
    text = text
        .replace("%реферал_имя%", &first)
        .replace("%покупатель_имя%", &first)
        .replace("%реферал_логин%", &name)
        .replace("%покупатель_логин%", &name)
        .replace("%реферальный_уровень%", &level.to_string());
    if !signup {
        let r = one(
            c,
            "SELECT e.reward_minor,e.reward_currency,e.reward_days,p.nominal_amount_minor,p.base_currency,p.period_days,p.description FROM payment_referral_effects e JOIN payments p ON p.order_id=e.order_id WHERE p.order_id=? AND e.level=? AND e.referrer_id=?",
            params![s(&item["order_id"]), level, n(&item["recipient"])],
        )?;
        if r.is_null() {
            return Ok(String::new());
        }
        let seed = db::seed(&setting(c, "installation_language")?, false)?;
        let days = |v: &Value| s(&seed["ui.format.days_short"]).replace("%days%", &v.to_string());
        let money =
            |v: &Value, cur: &Value| format!("{} {}", payment::amount(n(v), s(cur)), html(s(cur)));
        let reward = if n(&r["reward_days"]) > 0 {
            days(&r["reward_days"])
        } else {
            money(&r["reward_minor"], &r["reward_currency"])
        };
        text = text
            .replace("%платеж_тариф%", &html(s(&r["description"])))
            .replace(
                "%платеж_сумма%",
                &money(&r["nominal_amount_minor"], &r["base_currency"]),
            )
            .replace("%платеж_срок%", &days(&r["period_days"]))
            .replace("%реферальное_вознаграждение%", &reward);
    }
    Ok(text)
}
pub async fn ack(app: &App, id: String) -> Result<()> {
    db::run(&app.db, move |c| {
        c.execute("DELETE FROM rust_notices WHERE id=?", [id])?;
        Ok(())
    })
    .await
}
async fn deliver(app: &App, row: Value) -> Result<()> {
    let chat = n(&row["telegram_id"]);
    let uid = n(&row["recipient"]);
    let view = if row["kind"] == "paid" {
        telegram::checkout(app, uid, chat, s(&row["order_id"]), "read").await?
    } else {
        let body = db::run(&app.db, move |c| referral_text(c, &row)).await?;
        if body.is_empty() {
            return Ok(());
        }
        telegram::page(&body, vec![vec![telegram::home(app)]])
    };
    telegram::deliver(app, chat, 0, view).await
}
pub async fn run(app: &App) -> Result<()> {
    let batch=db::run(&app.db,|c|rows(c,"SELECT t.*,u.telegram_id FROM rust_notices t JOIN users u ON u.id=t.recipient WHERE t.next_at<=unixepoch()
        AND NOT EXISTS(SELECT 1 FROM telegram_preferences e WHERE e.user_id=u.id AND e.telegram=0)
        AND u.is_bot_blocked=0 AND u.is_banned=0 AND u.telegram_id>0 AND u.deletion_pending=0 AND u.merged_into_user_id IS NULL
        AND (t.order_id IS NULL OR EXISTS(SELECT 1 FROM payments p WHERE t.order_id=p.order_id AND p.status='paid' AND p.fulfillment_status='completed'))
        ORDER BY t.next_at LIMIT 32",[])).await?;
    for row in batch {
        let id = s(&row["id"]).to_owned();
        if deliver(app, row).await.is_ok() {
            ack(app, id).await?
        } else {
            db::run(&app.db,move|c|{
                c.execute("UPDATE rust_notices SET attempts=attempts+1,next_at=unixepoch()+min(3600,30*(1<<min(attempts,8))) WHERE id=?",[id])?;
                Ok(())
            }).await?;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    Ok(())
}
