use crate::*;
use telegram::{btn, page, remember, render};

const BAD: &str = "action_unavailable";
const GB: i64 = 1 << 30;

pub fn prices(c: &Connection, base: &str) -> Result<(i64, i64, i64)> {
    let price = |key| -> Result<i64> {
        Ok(payment::parse_amount(&setting(c, key)?, base).unwrap_or_default())
    };
    let size = setting(c, "addon_traffic_gb")?
        .parse::<i64>()
        .ok()
        .filter(|n| (1..=100000).contains(n))
        .unwrap_or_default();
    let traffic = if size > 0 {
        price("addon_traffic_price")?
    } else {
        0
    };
    Ok((price("addon_device_price")?, traffic, size))
}

fn offers(c: &Connection, uid: i64, kid: i64) -> Result<Vec<Value>> {
    let base = setting(c, "base_currency")?;
    let (device, traffic, size) = prices(c, &base)?;
    if device == 0 && traffic == 0 {
        return Ok(vec![]);
    }
    let k = api::owned(c, uid, kid)?;
    let summary = api::summary(c, uid, kid)?;
    let renewal = one(
        c,
        "SELECT 1 FROM payments WHERE vpn_key_id=? AND purpose='key_renewal' AND status='pending'",
        [kid],
    )?;
    if k["is_banned"] != 0
        || k["deadline"].as_i64().is_some_and(|x| x <= now())
        || summary["actions"]["key.rename.start"]["allowed"] != true
        || !matches!(
            s(&summary["state"]),
            "active" | "exhausted" | "unconfigured"
        )
        || !renewal.is_null()
    {
        return Ok(vec![]);
    }
    let devices = k["max_ips_override"].as_i64().unwrap_or(n(&k["max_ips"]));
    let limit = n(&k["traffic_limit"]);
    let mut list = vec![];
    let mut add = |kind: &str, cost: i64, old: i64, new: i64| {
        list.push(json!({
            "kind":kind,"price":cost,"currency":base,"old":old,"new":new,"kid":kid,
            "uid":uid,"tariff":k["tariff_id"],"expires":k["expires_at"]
        }))
    };
    if device > 0 && (1..999).contains(&devices) && summary["state"] != "exhausted" {
        add("device", device, devices, devices + 1);
    }
    if traffic > 0
        && limit > 0
        && let Some(new) = limit.checked_add(size * GB)
    {
        add("traffic", traffic, limit, new);
    }
    Ok(list)
}

fn description(seed: &Value, q: &Value) -> String {
    let base = s(&q["currency"]);
    let amount = payment::amount(n(&q["price"]), base);
    let item = if q["kind"] == "device" {
        format!("📱 +{}", s(&seed["addon.device"]))
    } else {
        format!(
            "📊 +{} {}",
            (n(&q["new"]) - n(&q["old"])) / GB,
            s(&seed["addon.gb"])
        )
    };
    format!("{item} · {amount} {base}")
}
pub fn buttons(c: &Connection, seed: &Value, uid: i64, kid: i64) -> Result<Vec<Vec<Value>>> {
    Ok(offers(c, uid, kid)?
        .iter()
        .map(|q| {
            vec![btn(
                &description(seed, q),
                &format!("extra:{kid}:{}", s(&q["kind"])),
            )]
        })
        .collect())
}

fn charge(c: &mut Connection, uid: i64, kid: i64, q: &Value, nonce: &str) -> Result<()> {
    let tx = c.transaction()?;
    require(offers(&tx, uid, kid)?.contains(q), BAD)?;
    let cost = n(&q["price"]);
    let updated=tx.execute("UPDATE users SET personal_balance=personal_balance-?1 WHERE id=?2 AND personal_balance>=?1 AND is_banned=0 AND merged_into_user_id IS NULL AND deletion_pending=0",params![cost,uid])?;
    require(updated == 1, "balance_insufficient")?;
    tx.execute("INSERT INTO balance_operations(user_id,operation_type,delta_cents,delta_minor,currency,balance_before,balance_after,source,reason,reference_type,reference_id,metadata)
        SELECT id,'debit',-?1,-?1,?2,personal_balance+?1,personal_balance,'subscription',?3,'addon',?4,?5 FROM users WHERE id=?6",
        params![cost,s(&q["currency"]),s(&q["kind"]),nonce,q.to_string(),uid])?;
    let sql = if q["kind"] == "device" {
        "UPDATE vpn_keys SET max_ips_override=? WHERE id=? AND user_id=?"
    } else {
        "UPDATE vpn_keys SET traffic_limit=?,traffic_notified_pct=100 WHERE id=? AND user_id=?"
    };
    require(tx.execute(sql, [n(&q["new"]), kid, uid])? == 1, BAD)?;
    tx.execute("INSERT INTO mail_queue(user_id,kind,payload) SELECT user_id,?,? FROM contact WHERE user_id=? AND email IS NOT NULL",params![if q["kind"]=="device"{"devices"}else{"traffic"},json!({"amount":cost,"currency":q["currency"]}).to_string(),uid])?;
    lifecycle::log(&tx, kid, "key_plan_changed", nonce, q)?;
    tx.execute("INSERT INTO rust_key_sync(key_id,reset_stage) VALUES(?,'admin-push') ON CONFLICT(key_id) DO UPDATE SET reset_stage='admin-push',next_try=0",[kid])?;
    tx.commit()?;
    Ok(())
}

pub fn device_name(device: &Value) -> String {
    let model = s(&device["device_model"]);
    let os = s(&device["device_os"]);
    format!("{model} {os} #{}", s(&device["id"]))
        .trim()
        .to_owned()
}

pub async fn handle(
    app: &App,
    uid: i64,
    chat: i64,
    cmd: &str,
    previous: Value,
    idem: String,
) -> Result<Value> {
    let parts = cmd.split(':').collect::<Vec<_>>();
    let [action, key, value] = parts.as_slice() else {
        bail!(Fault(BAD))
    };
    let kid = key.parse::<i64>()?;
    let seed = &app.seed;
    let back = |target: &str| {
        vec![btn(
            s(&seed["page.key_devices.button.btn_key_devices_back"]),
            &format!("{target}:{kid}"),
        )]
    };
    match *action {
        "extra" => {
            let (options,balance)=db::run(&app.db,move |c|Ok((offers(c,uid,kid)?,n(&one(c,"SELECT personal_balance FROM users WHERE id=?",[uid])?["personal_balance"])))).await?;
            let q = options
                .iter()
                .find(|q| q["kind"] == *value)
                .ok_or(Fault(BAD))?;
            let base = s(&q["currency"]);
            if balance < n(&q["price"]) {
                let money = |v| format!("{} {base}", payment::amount(v, base));
                let title = s(&seed["page.balance_insufficient.text"])
                    .replace("%payment_balance%", &money(balance))
                    .replace("%payment_amount%", &money(n(&q["price"])));
                return Ok(page(
                    &title,
                    vec![
                        vec![btn(s(&seed["addon.topup"]), "cmd_balance_topup")],
                        back("key"),
                    ],
                ));
            }
            let confirm = format!("charge:{kid}:{}", token(12));
            remember(app, chat, json!({"confirm":confirm,"quote":q})).await;
            Ok(page(
                &html(&description(seed, q)),
                vec![vec![btn(s(&seed["addon.pay"]), &confirm)], back("key")],
            ))
        }
        "charge" => {
            require(previous["confirm"] == cmd, BAD)?;
            let _guard = keys::lock(uid).lock().await;
            db::run(&app.db, move |c| {
                charge(c, uid, kid, &previous["quote"], s(&previous["confirm"]))
            })
            .await?;
            let pending = admin_keys::apply(app, uid, kid).await.is_err();
            drop(_guard);
            let mut view = telegram::key_card(app, uid, kid).await?;
            if pending {
                view["text"] = json!(format!(
                    "⏳ {}\n\n{}",
                    s(&seed["addon.pending"]),
                    s(&view["text"])
                ))
            }
            Ok(view)
        }
        "device" => {
            let result = keys::read(app, uid, kid, "devices").await?;
            let device = result["devices"]
                .as_array()
                .and_then(|list| list.iter().find(|d| d["id"] == *value))
                .ok_or(Fault(BAD))?;
            let confirm = format!("unlink:{kid}:{}", token(12));
            remember(
                app,
                chat,
                json!({"confirm":confirm,"device":value.parse::<i64>()?}),
            )
            .await;
            Ok(page(
                &html(&device_name(device)),
                vec![
                    vec![btn(s(&seed["addon.remove"]), &confirm)],
                    back("devices"),
                ],
            ))
        }
        "unlink" => {
            require(previous["confirm"] == cmd, BAD)?;
            keys::mutate(
                app,
                uid,
                kid,
                "device",
                json!({"device":previous["device"]}),
                idem,
            )
            .await?;
            let result = keys::read(app, uid, kid, "devices").await?;
            render(
                app,
                uid,
                "key_devices",
                json!({"kid":kid,"devices":result["devices"]}),
            )
            .await
        }
        _ => bail!(Fault(BAD)),
    }
}

#[test]
fn no_charge_on_stale_price_or_insufficient_funds() -> Result<()> {
    let mut c = db::open(Path::new(":memory:"), "ru")?;
    let uid = db::user(&c, &Value::Null, "")?;
    assert!(!api::balance_enabled(&c)?);
    c.execute(
        "INSERT INTO vpn_keys(user_id,tariff_id,max_ips_override,traffic_limit) VALUES(?,1,2,0)",
        [uid],
    )?;
    assert!(offers(&c, uid, 1)?.is_empty());
    set(&c, "addon_device_price", "25")?;
    set(&c, "addon_traffic_price", "100")?;
    set(&c, "addon_traffic_gb", "5")?;
    assert!(api::balance_enabled(&c)?);
    let items = offers(&c, uid, 1)?;
    assert_eq!(items.len(), 1);
    let q = &items[0];
    assert!(charge(&mut c, uid, 1, q, "low").is_err());
    c.execute("UPDATE users SET personal_balance=10000", [])?;
    set(&c, "addon_device_price", "26")?;
    assert!(charge(&mut c, uid, 1, q, "changed").is_err());
    assert_eq!(api::owned(&c, uid, 1)?["max_ips_override"], 2);
    assert_eq!(
        one(&c, "SELECT personal_balance FROM users", [])?["personal_balance"],
        10000
    );
    assert!(one(&c, "SELECT * FROM balance_operations", [])?.is_null());
    Ok(())
}
