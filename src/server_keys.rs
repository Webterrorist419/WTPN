//! Local handoff between panels. Never create an account or modify 3x-ui here.
use crate::*;
use panel::{Panel, integer, truth};
use std::collections::{BTreeMap, BTreeSet};

pub fn detach(tx: &rusqlite::Transaction<'_>, sid: i64, count: usize) -> Result<()> {
    tx.execute(
        "INSERT INTO rust_detached_keys(key_id,panel_email,sub_id)
        SELECT id,panel_email,sub_id FROM vpn_keys WHERE server_id=?",
        [sid],
    )?;
    require(
        tx.execute(
            "UPDATE vpn_keys SET server_id=NULL,panel_email=NULL,sub_id=NULL,
        panel_term_checked_at=NULL WHERE server_id=?",
            [sid],
        )? == count,
        "conflict",
    )
}

pub async fn load(app: &App, sid: i64) -> String {
    if app.cfg.free() {
        return String::new();
    }
    let result = async {
        let server = panel::server(app, sid).await?;
        let panel = Panel::connect(app, server.clone()).await?;
        let clients = tokio::time::timeout(
            std::time::Duration::from_secs(45),
            panel_sync::import_inventory(&panel),
        )
        .await??;
        db::run(&app.db, move |c| {
            let tx = c.transaction()?;
            require(
                one(&tx, "SELECT * FROM servers WHERE id=?", [sid])? == server,
                "conflict",
            )?;
            let report = import(&tx, sid, &clients)?;
            tx.commit()?;
            Ok(report)
        })
        .await
    }
    .await;
    match result {
        Ok(report) => report,
        Err(error) => {
            tracing::warn!(
                sid,
                code = error.downcast_ref::<Fault>().map_or("read_failed", |e| e.0),
                "Server key import failed"
            );
            "⚠️ Не удалось подгрузить ключи. Проверьте доступ к списку клиентов 3x-ui и нажмите «Подгрузить ключи из 3x-ui» в карточке сервера.".into()
        }
    }
}

fn telegram_id(row: &Value) -> Option<i64> {
    let tg = &row["tgId"];
    if tg.is_null() || *tg == 0 || *tg == "0" || *tg == "" {
        return Some(0);
    }
    let id = integer(tg);
    (1..(1i64 << 52)).contains(&id).then_some(id)
}

fn valid_sub(sub: &str) -> bool {
    !sub.is_empty()
        && sub.len() <= 256
        && sub
            .bytes()
            .all(|v| v.is_ascii_alphanumeric() || b"._-".contains(&v))
}

// An exact saved pair also identifies web-only accounts. Never guess from a username.
fn owner(c: &Connection, email: &str, sub: &str, tg: i64) -> Result<Option<(i64, Option<i64>)>> {
    let matches=rows(c,"SELECT k.id,k.user_id,d.panel_email,u.telegram_id,u.is_banned,u.deletion_pending,u.merged_into_user_id
        FROM rust_detached_keys d JOIN vpn_keys k ON k.id=d.key_id JOIN users u ON u.id=k.user_id
        WHERE d.sub_id=? AND k.server_id IS NULL",[sub])?;
    if let [k] = matches.as_slice() {
        if k["is_banned"] != 0
            || k["deletion_pending"] != 0
            || !k["merged_into_user_id"].is_null()
            || (tg > 0 && k["telegram_id"] != tg)
            || (tg == 0 && k["panel_email"] != email)
        {
            return Ok(None);
        }
        return Ok(Some((n(&k["user_id"]), Some(n(&k["id"])))));
    }
    if tg == 0 || !matches.is_empty() {
        return Ok(None);
    }
    let user = one(
        c,
        "SELECT id FROM users WHERE telegram_id=? AND is_banned=0 AND deletion_pending=0 AND merged_into_user_id IS NULL",
        [tg],
    )?;
    let Some(uid) = user["id"].as_i64() else {
        return Ok(None);
    };
    if !one(
        c,
        "SELECT 1 FROM rust_detached_keys d JOIN vpn_keys k ON k.id=d.key_id
        WHERE lower(d.panel_email)=lower(?) AND k.user_id!=? LIMIT 1",
        params![email, uid],
    )?
    .is_null()
    {
        return Ok(None);
    }
    let keys = rows(
        c,
        "SELECT k.id,d.key_id FROM vpn_keys k LEFT JOIN rust_detached_keys d ON d.key_id=k.id WHERE k.user_id=?",
        [uid],
    )?;
    Ok(match keys.as_slice() {
        [] if keys::available(c, uid)? => Some((uid, None)),
        [k] if k["key_id"].is_number() => Some((uid, k["id"].as_i64())),
        _ => None,
    })
}

fn import(c: &Connection, sid: i64, clients: &BTreeMap<String, Value>) -> Result<String> {
    let groups = rows(
        c,
        "SELECT group_id FROM server_groups WHERE server_id=? ORDER BY group_id",
        [sid],
    )?;
    let hwid = setting(c, "device_limit_mode")? == "hwid";
    let mut existing = BTreeSet::new();
    let mut names = BTreeSet::new();
    for row in rows(
        c,
        "SELECT sub_id,panel_email FROM vpn_keys WHERE server_id IS NOT NULL",
        [],
    )? {
        existing.insert(s(&row["sub_id"]).to_owned());
        names.insert(s(&row["panel_email"]).to_lowercase());
    }
    let mut emails = BTreeMap::new();
    let mut subs = BTreeMap::new();
    let mut owners = BTreeMap::new();
    let mut candidates = Vec::new();
    let mut attached = 0;
    for (email, row) in clients {
        if email.starts_with("free_wtpn_") {
            continue;
        }
        let sub = s(&row["subId"]);
        *emails.entry(email.to_lowercase()).or_insert(0) += 1;
        *subs.entry(sub).or_insert(0) += 1;
        if existing.contains(sub) {
            if !one(
                c,
                "SELECT id FROM vpn_keys WHERE server_id=? AND panel_email=? AND sub_id=?",
                params![sid, email, sub],
            )?
            .is_null()
            {
                attached += 1;
            }
            continue;
        }
        if !valid_sub(sub)
            || names.contains(&email.to_lowercase())
            || email.chars().any(char::is_control)
        {
            continue;
        }
        let Some(tg) = telegram_id(row) else { continue };
        if let Some((uid, kid)) = owner(c, email, sub, tg)? {
            *owners.entry(uid).or_insert(0) += 1;
            candidates.push((uid, kid, email, sub, row));
        }
    }
    let (mut restored, mut added) = (0, 0);
    for (uid, kid, email, sub, row) in candidates {
        if emails[&email.to_lowercase()] != 1
            || subs[sub] != 1
            || owners[&uid] != 1
            || !truth(&row["enable"])
        {
            continue;
        }
        let Some(expiry) = row["expiryTime"].as_i64() else {
            continue;
        };
        if expiry == i64::MIN || chrono::DateTime::from_timestamp_millis(expiry.abs()).is_none() {
            continue;
        }
        let used = row["traffic"]["up"]
            .as_i64()
            .zip(row["traffic"]["down"].as_i64())
            .filter(|(up, down)| *up >= 0 && *down >= 0)
            .and_then(|(up, down)| up.checked_add(down));
        if let Some(kid) = kid {
            if !lifecycle::available(c, kid)? {
                continue;
            }
            let key = api::owned(c, uid, kid)?;
            let previous = one(
                c,
                "SELECT sub_id FROM rust_detached_keys WHERE key_id=?",
                [kid],
            )?;
            let carried = if previous["sub_id"] == sub {
                n(&one(
                    c,
                    "SELECT carried FROM rust_traffic_offsets WHERE key_id=? AND sub_id=?",
                    params![kid, sub],
                )?["carried"])
            } else {
                0
            };
            let usage = used
                .unwrap_or_default()
                .saturating_add(carried)
                .max(n(&key["traffic_used"]));
            let offset = used.map_or(carried, |bytes| usage - bytes);
            require(c.execute("UPDATE vpn_keys SET server_id=?1,panel_email=?2,sub_id=?3,
                traffic_used=?4,panel_term_expiry_ms=?5,panel_term_enabled=1,panel_term_checked_at=unixepoch(),
                expires_at=CASE WHEN first_use_duration_ms IS NOT NULL AND ?5>0 THEN datetime(?5/1000,'unixepoch') ELSE expires_at END
                WHERE id=?6 AND user_id=?7 AND server_id IS NULL",params![sid,email,sub,usage,expiry,kid,uid])?==1,"conflict")?;
            c.execute(
                "INSERT OR REPLACE INTO rust_traffic_offsets(key_id,sub_id,carried) VALUES(?,?,?)",
                params![kid, sub, offset],
            )?;
            restored += 1;
        } else {
            let [group] = groups.as_slice() else { continue };
            let Some(cap) = row["totalGB"].as_i64() else {
                continue;
            };
            let devices = integer(&row[if hwid { "limitHwid" } else { "limitIp" }]);
            if cap < 0 || (cap > 0 && used.is_none()) || !(0..=999).contains(&devices) {
                continue;
            }
            let tariff = admin_keys::custom(c, n(&group["group_id"]))?;
            let number:i64=c.query_row("UPDATE users SET last_key_number=coalesce(last_key_number,0)+1 WHERE id=? RETURNING last_key_number",[uid],|r|r.get(0))?;
            let label = format!("{} {number}", setting(c, "key_name_prefix")?);
            c.execute("INSERT INTO vpn_keys(user_id,server_id,tariff_id,panel_email,sub_id,custom_name,
                traffic_used,traffic_limit,traffic_limit_override,max_ips_override,traffic_updated_at,
                panel_term_enabled,panel_term_checked_at,panel_term_expiry_ms,first_use_duration_ms,expires_at)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?8,?9,CURRENT_TIMESTAMP,1,unixepoch(),?10,
                CASE WHEN ?10<0 THEN -?10 END,CASE WHEN ?10>0 THEN datetime(?10/1000,'unixepoch') END)",
                params![uid,sid,tariff,email,sub,label,used.unwrap_or_default(),cap,devices,expiry])?;
            added += 1;
        }
    }
    let skipped = clients.len() - restored - added - attached;
    Ok(format!(
        "🔑 Восстановлено привязок — {restored}. Добавлено ключей — {added}. Уже привязано — {attached}. Пропущено — {skipped}."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn database() -> Result<Connection> {
        let c = db::open(Path::new(":memory:"), "ru")?;
        c.execute_batch("INSERT INTO servers(name,host,port,web_base_path,login,password) VALUES ('old','old',1,'/','',''),('new','new',2,'/','','');
            INSERT INTO server_groups VALUES (1,1),(2,1);
            INSERT INTO users(telegram_id,referral_code) VALUES (10,'ten'),(20,'twenty');
            INSERT INTO vpn_keys(user_id,server_id,panel_email,sub_id,tariff_id,first_use_duration_ms,panel_term_expiry_ms,panel_term_enabled)
            VALUES (1,1,'original','abc',1,3600000,1000,1);
            INSERT INTO payments(user_id,tariff_id,order_id,payment_type,vpn_key_id,period_days,status,purpose,fulfillment_status,fulfilled_at)
            VALUES(1,1,'ord','trial',1,30,'paid','trial','completed',CURRENT_TIMESTAMP);")?;
        Ok(c)
    }
    #[test]
    fn detach_is_atomic_and_preserves_history() -> Result<()> {
        let mut c = database()?;
        {
            let tx = c.transaction()?;
            assert!(detach(&tx, 1, 2).is_err());
        }
        assert_eq!(api::owned(&c, 1, 1)?["server_id"], 1);
        let tx = c.transaction()?;
        detach(&tx, 1, 1)?;
        tx.execute("DELETE FROM servers WHERE id=1", [])?;
        tx.commit()?;
        let summary = api::summary(&c, 1, 1)?;
        assert_eq!(summary["state"], "expired");
        assert_eq!(summary["actions"]["key.configure.start"]["allowed"], false);
        assert_eq!(
            one(
                &c,
                "SELECT vpn_key_id FROM payments WHERE order_id='ord'",
                []
            )?["vpn_key_id"],
            1
        );
        db::check(&c)
    }
    #[test]
    fn reject_conflicting_owners_and_duplicate_subscriptions() -> Result<()> {
        let mut c = database()?;
        let tx = c.transaction()?;
        detach(&tx, 1, 1)?;
        let client =
            |tg, sub: &str| json!({"subId":sub,"tgId":tg,"expiryTime":0,"totalGB":0,"enable":true});
        for (email, row) in [
            ("original", client(20, "abc")),
            ("different", client(0, "abc")),
            ("original", client(20, "other")),
        ] {
            import(&tx, 2, &BTreeMap::from([(email.into(), row)]))?;
        }
        import(
            &tx,
            2,
            &BTreeMap::from([
                ("one".into(), client(10, "collision")),
                ("two".into(), client(20, "collision")),
            ]),
        )?;
        assert!(one(&tx, "SELECT id FROM vpn_keys WHERE server_id=2", [])?.is_null());
        assert_eq!(one(&tx, "SELECT count(*) AS n FROM vpn_keys", [])?["n"], 1);
        db::check(&tx)
    }
}
