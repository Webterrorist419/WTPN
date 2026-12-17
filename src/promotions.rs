//! Administer discounts stored in the same tables as the checkout snapshots.
use crate::*;
use rand::Rng;
use telegram::{btn, page, remember};
const BAD: &str = "invalid_request";
const STALE: &str = "action_unavailable";
const PER_PAGE: i64 = 8;
fn number(text: &str, min: i64, max: i64) -> Result<i64> {
    let x = text.parse::<i64>().map_err(|_| Fault(BAD))?;
    require((min..=max).contains(&x), BAD)?;
    Ok(x)
}
fn expiry(text: &str) -> Result<Option<String>> {
    if matches!(text, "0" | "-" | "нет" | "Нет") {
        return Ok(None);
    }
    let date = if let Ok(days) = text.parse::<u64>() {
        chrono::Utc::now()
            .date_naive()
            .checked_add_days(chrono::Days::new(days))
    } else {
        chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()
    }
    .ok_or(Fault(BAD))?;
    require(
        date <= chrono::NaiveDate::from_ymd_opt(9999, 12, 31).unwrap(),
        BAD,
    )?;
    Ok(Some(format!("{date} 23:59:59")))
}
fn unused(c: &Connection, code: &str) -> Result<bool> {
    Ok(one(
        c,
        "SELECT 1 FROM promo_codes WHERE code=? COLLATE NOCASE LIMIT 1",
        [code],
    )?
    .is_null())
}
fn generate(
    c: &mut Connection,
    chat: i64,
    pct: i64,
    days: i64,
    count: i64,
) -> Result<(i64, Vec<String>)> {
    require(
        (1..=500).contains(&count) && (0..=100).contains(&pct) && days > 0,
        BAD,
    )?;
    let tx = c.transaction()?;
    let until = one(
        &tx,
        "SELECT datetime('now','+'||?||' days') AS expiry",
        [days],
    )?;
    require(until["expiry"].is_string(), BAD)?;
    let mut codes = vec![];
    let mut first = 0;
    for _ in 0..count {
        let code = loop {
            let code: String = rand::rngs::OsRng
                .sample_iter(rand::distributions::Alphanumeric)
                .take(10)
                .map(char::from)
                .collect();
            if unused(&tx, &code)? {
                break code;
            }
        };
        tx.execute("INSERT INTO promo_codes(type,code,discount_percent,expires_at,activation_limit,source,created_by_admin_id,snapshot_discount_percent,snapshot_lifetime_days,snapshot_generated_at)
            VALUES('coupon',?1,?2,?3,1,'admin_generated',?4,?2,?5,CURRENT_TIMESTAMP)", params![&code,pct,s(&until["expiry"]),chat,days])?;
        if first == 0 {
            first = tx.last_insert_rowid();
        }
        codes.push(code);
    }
    tx.commit()?;
    Ok((first, codes))
}
fn list(c: &Connection, kind: &str, start: i64) -> Result<Value> {
    let title = match kind {
        "coupon" => "Купоны",
        "promo" => "Промокоды",
        _ => bail!(Fault(BAD)),
    };
    let mut kb = vec![vec![btn("➕ Создать", &format!("admin_addpromo:{kind}"))]];
    if kind == "coupon" {
        kb.push(vec![btn("🎟 Сгенерировать партию", "admin_coupon_batch")]);
        kb.push(vec![btn("⚙️ Автоматические купоны", "admin_coupons_auto")]);
    }
    let mut items = rows(
        c,
        "SELECT id,code,discount_percent,is_active FROM promo_codes WHERE type=? ORDER BY id DESC LIMIT ? OFFSET ?",
        params![kind, PER_PAGE + 1, start],
    )?;
    let has_more = items.len() > PER_PAGE as usize;
    items.truncate(PER_PAGE as usize);
    for v in items {
        kb.push(vec![btn(
            &format!(
                "{} {} · {}%",
                if v["is_active"] == 1 { "✅" } else { "⬜" },
                s(&v["code"]),
                v["discount_percent"]
            ),
            &format!("admin_promo_view:{}", v["id"]),
        )]);
    }
    let mut nav = vec![];
    if start > 0 {
        nav.push(btn(
            "◀️",
            &format!("admin_codes:{kind}:{}", (start - PER_PAGE).max(0)),
        ));
    }
    if has_more {
        nav.push(btn(
            "▶️",
            &format!("admin_codes:{kind}:{}", start + PER_PAGE),
        ));
    }
    if !nav.is_empty() {
        kb.push(nav);
    }
    kb.push(vec![btn("⬅️ Назад", "admin_marketing")]);
    Ok(page(title, kb))
}
fn get(c: &Connection, id: i64) -> Result<Value> {
    let v = one(c, "SELECT * FROM promo_codes WHERE id=?", [id])?;
    require(!v.is_null(), STALE)?;
    Ok(v)
}
fn revision(v: &Value) -> String {
    digest(v.to_string())[..16].to_owned()
}
fn details(c: &Connection, v: &Value) -> Result<Value> {
    let id = n(&v["id"]);
    let promo = v["type"] == "promo";
    let enabled = v["is_active"] == 1;
    let code = html(s(&v["code"]));
    let until = v["expires_at"].as_str().unwrap_or("без срока");
    let limit = v["activation_limit"]
        .as_i64()
        .map(|n| n.to_string())
        .unwrap_or("∞".into());
    let mut text = format!(
        "<b>{}</b> <code>{code}</code>\nСкидка {}%\nСрок действия — {until}\nИспользовано {} из {limit}\n{}",
        if promo {
            "Промокод"
        } else {
            "Купон"
        },
        v["discount_percent"],
        v["usage_count"],
        if enabled {
            "Включён"
        } else {
            "Выключен"
        }
    );
    let mut kb = vec![];
    if promo {
        let user = setting(c, "web_bot_username")?;
        if !user.is_empty() {
            let host = html(&setting(c, "telegram_link_domain")?);
            text.push_str(&format!("\nhttps://{host}/{}?start=pr_{code}", html(&user)));
        }
        kb.push(vec![
            btn("Скидка", &format!("admin_promo_edit:{id}:discount")),
            btn("Срок", &format!("admin_promo_edit:{id}:expires")),
            btn("Лимит", &format!("admin_promo_edit:{id}:limit")),
        ]);
    }
    kb.push(vec![btn(
        if enabled {
            "Выключить"
        } else {
            "Включить"
        },
        &format!("admin_promo_toggle:{id}:{}", revision(v)),
    )]);
    kb.push(vec![btn(
        "⬅️ Назад",
        &format!("admin_codes:{}", s(&v["type"])),
    )]);
    Ok(page(&text, kb))
}

fn question(field: &str) -> Result<&'static str> {
    Ok(match field {
        "discount" => "Укажите скидку от 0 до 100 процентов.",
        "expires" => {
            "Введите дату в формате ГГГГ-ММ-ДД или количество дней. Для бессрочного промокода введите 0."
        }
        "limit" => "Укажите лимит активаций. Введите 0 для снятия лимита.",
        _ => bail!(Fault(BAD)),
    })
}
fn change(
    c: &mut Connection,
    id: i64,
    action: &str,
    field: &str,
    stamp: &str,
    raw: &str,
) -> Result<Value> {
    let tx = c.transaction()?;
    let v = get(&tx, id)?;
    require(revision(&v) == stamp, STALE)?;
    if action == "admin_promo_toggle" {
        tx.execute(
            "UPDATE promo_codes SET is_active=1-is_active,updated_at=CURRENT_TIMESTAMP WHERE id=?",
            [id],
        )?;
    } else {
        require(v["type"] == "promo", BAD)?;
        match field{
            "discount"=>tx.execute("UPDATE promo_codes SET discount_percent=?,updated_at=CURRENT_TIMESTAMP WHERE id=?",[number(raw,0,100)?,id])?,
            "expires"=>tx.execute("UPDATE promo_codes SET expires_at=?,updated_at=CURRENT_TIMESTAMP WHERE id=?",params![expiry(raw)?,id])?,
            "limit"=>tx.execute("UPDATE promo_codes SET activation_limit=nullif(?,0),updated_at=CURRENT_TIMESTAMP WHERE id=?",[number(raw,0,i64::MAX)?,id])?,
            _=>bail!(Fault(BAD))
        };
    }
    let out = details(&tx, &get(&tx, id)?)?;
    tx.commit()?;
    Ok(out)
}
fn create(c: &mut Connection, chat: i64, kind: &str, input: &str) -> Result<Value> {
    let parts = input.split('|').map(str::trim).collect::<Vec<_>>();
    require(parts.len() == 4 && matches!(kind, "promo" | "coupon"), BAD)?;
    let code = parts[0];
    require(
        !code.is_empty() && code.bytes().all(|b| b.is_ascii_alphanumeric()),
        BAD,
    )?;
    let pct = number(parts[1], 0, 100)?;
    let end = expiry(parts[2])?;
    let max = number(parts[3], 0, i64::MAX)?;
    let tx = c.transaction()?;
    require(unused(&tx, code)?, STALE)?;
    if kind == "coupon" {
        let days = number(parts[2], 1, 3652058)?;
        require(max == 1, BAD)?;
        tx.execute("INSERT INTO promo_codes(type,code,discount_percent,expires_at,activation_limit,created_by_admin_id,snapshot_discount_percent,snapshot_lifetime_days,snapshot_generated_at)
            VALUES('coupon',?1,?2,datetime('now','+'||?3||' days'),1,?4,?2,?3,CURRENT_TIMESTAMP)",params![code,pct,days,chat])?;
    } else {
        tx.execute("INSERT INTO promo_codes(type,code,discount_percent,expires_at,activation_limit,created_by_admin_id)
            VALUES('promo',?,?,?,nullif(?,0),?)",params![code,pct,end,max,chat])?;
    }
    let out = details(&tx, &get(&tx, tx.last_insert_rowid())?)?;
    tx.commit()?;
    Ok(out)
}

pub async fn handle(app: &App, chat: i64, cmd: &str, raw: &str, previous: &Value) -> Result<Value> {
    let mut args = cmd.split(':');
    let action = args.next().unwrap_or_default();
    let arg = args.next().unwrap_or_default();
    let param = args.next().unwrap_or_default();
    let id = arg.parse::<i64>().unwrap_or_default();
    let cancel = vec![vec![btn("⬅️ Назад", "admin_marketing")]];
    let input = raw.to_string();
    match action {
        "admin_codes" => {
            let start = number(
                if param.is_empty() { "0" } else { param },
                0,
                i64::MAX - PER_PAGE,
            )?;
            let kind = arg.to_owned();
            db::run(&app.db, move |c| list(c, &kind, start)).await
        }
        "admin_coupon_batch" => {
            remember(app, chat, json!({"next":"admin_coupon_generate"})).await;
            Ok(page(
                "Введите скидку в процентах, срок в днях и количество купонов через |. Можно создать от 1 до 500 одноразовых купонов.\n<code>25 | 30 | 10</code>",
                cancel,
            ))
        }
        "admin_coupon_generate" => {
            require(previous["next"] == cmd, STALE)?;
            let fields = raw.split('|').map(str::trim).collect::<Vec<_>>();
            require(fields.len() == 3, BAD)?;
            let pct = number(fields[0], 0, 100)?;
            let days = number(fields[1], 1, 3652058)?;
            let count = number(fields[2], 1, 500)?;
            let (first, codes) =
                db::run(&app.db, move |c| generate(c, chat, pct, days, count)).await?;
            let mut chunks = codes.chunks(300);
            let format_codes = |chunk: &[String]| {
                format!(
                    "Партия №{first} · {count} шт. · скидка {pct}% · {days} сут.\n<pre>{}</pre>",
                    chunk.join("\n")
                )
            };
            let last = chunks.next_back().ok_or(Fault(BAD))?;
            for chunk in chunks {
                telegram::call(
                    app,
                    "sendMessage",
                    json!({"chat_id":chat,"text":format_codes(chunk),"parse_mode":"HTML"}),
                )
                .await?;
            }
            Ok(page(
                &format_codes(last),
                vec![vec![btn("Купоны", "admin_codes:coupon")]],
            ))
        }
        "admin_addpromo" => {
            require(matches!(arg, "promo" | "coupon"), BAD)?;
            let tip = if arg == "coupon" {
                "Для купонов укажите срок в днях и лимит 1.\n<code>TEST25 | 25 | 30 | 1</code>"
            } else {
                "Нулевой срок или лимит снимает соответствующее ограничение.\n<code>TEST25 | 25 | 2027-12-31 | 0</code>"
            };
            remember(app, chat, json!({"next":format!("admin_newpromo:{arg}")})).await;
            Ok(page(
                &format!("Код из латинских букв и цифр | скидка в % | срок | лимит\n{tip}"),
                cancel,
            ))
        }
        "admin_newpromo" => {
            require(previous["next"] == cmd, STALE)?;
            let kind = arg.to_owned();
            db::run(&app.db, move |c| create(c, chat, &kind, &input)).await
        }
        "admin_promo_view" => db::run(&app.db, move |c| details(c, &get(c, id)?)).await,
        "admin_promo_edit" => {
            let v = db::run(&app.db, move |c| get(c, id)).await?;
            require(v["type"] == "promo", BAD)?;
            let prompt = question(param)?;
            remember(
                app,
                chat,
                json!({"next":format!("admin_promo_save:{id}:{param}"),"stamp":revision(&v)}),
            )
            .await;
            Ok(page(prompt, cancel))
        }
        "admin_promo_toggle" | "admin_promo_save" => {
            let stamp = if action == "admin_promo_toggle" {
                param
            } else {
                require(previous["next"] == cmd, STALE)?;
                s(&previous["stamp"])
            }
            .to_string();
            let op = action.to_owned();
            let field = param.to_owned();
            db::run(&app.db, move |c| change(c, id, &op, &field, &stamp, &input)).await
        }
        _ => bail!(Fault(BAD)),
    }
}

#[test]
fn legacy_discounts_and_batch_bounds() -> Result<()> {
    let mut c = db::open(Path::new(":memory:"), "ru")?;
    create(&mut c, 42, "promo", "Sale25 | 25 | 0 | 0")?;
    let v = one(&c, "SELECT * FROM promo_codes WHERE code='Sale25'", [])?;
    let id = n(&v["id"]);
    assert!(v["activation_limit"].is_null() && v["expires_at"].is_null());
    assert!(create(&mut c, 42, "coupon", "sale25 | 20 | 30 | 1").is_err());
    assert!(create(&mut c, 42, "coupon", "Limit | 20 | 30 | 2").is_err());
    assert!(create(&mut c, 42, "promo", "Nope | 101 | 2027-02-29 | 0").is_err());
    assert!(expiry("2027-02-29").is_err());
    change(
        &mut c,
        id,
        "admin_promo_save",
        "expires",
        &revision(&v),
        "2028-02-29",
    )?;
    assert_eq!(get(&c, id)?["expires_at"], "2028-02-29 23:59:59");
    assert!(
        change(
            &mut c,
            id,
            "admin_promo_save",
            "discount",
            &revision(&v),
            "50"
        )
        .is_err()
    );
    for count in [0, 501] {
        assert!(generate(&mut c, 42, 35, 12, count).is_err());
    }
    let (_, items) = generate(&mut c, 42, 35, 12, 500)?;
    assert_eq!(items.len(), 500);
    assert!(
        items
            .iter()
            .all(|v| v.len() == 10 && v.bytes().all(|x| x.is_ascii_alphanumeric()))
    );
    assert_eq!(
        one(
            &c,
            "SELECT count(DISTINCT lower(code)) AS cnt FROM promo_codes WHERE type='coupon' AND activation_limit=1 AND source='admin_generated' AND snapshot_discount_percent=35 AND snapshot_lifetime_days=12 AND expires_at IS NOT NULL AND created_by_admin_id=42",
            []
        )?["cnt"],
        500
    );
    db::check(&c)
}
