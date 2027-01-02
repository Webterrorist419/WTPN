//! A trial reservation prevents duplicates. Only a verified panel client starts the term.
use crate::*;
use panel::Panel;

const UNAVAILABLE: &str = "panel_unavailable";
const BLOCKED: &str = "action_unavailable";

// Older releases marked the payment completed even if configuration never began.
// No previously bound, detached, renewed or administratively changed key qualifies.
pub fn unissued(c: &Connection, kid: i64) -> Result<Option<i64>> {
    let v=one(c,"SELECT p.period_days FROM trial_activations a
        JOIN vpn_keys k ON k.id=a.vpn_key_id AND k.user_id=a.user_id AND k.tariff_id=a.tariff_id
        JOIN users u ON u.id=k.user_id AND u.is_banned=0 AND u.deletion_pending=0 AND u.merged_into_user_id IS NULL
        JOIN payments p ON p.id=a.payment_id AND p.user_id=k.user_id AND p.vpn_key_id=k.id
        WHERE k.id=? AND p.purpose='trial' AND p.payment_type='trial' AND p.status='paid'
        AND p.period_days>=0 AND p.fulfillment_status IN ('pending','completed')
        AND k.server_id IS NULL AND k.sub_id IS NULL AND k.panel_email IS NULL
        AND k.panel_term_checked_at IS NULL AND k.panel_term_expiry_ms IS NULL AND k.panel_term_enabled IS NULL
        AND k.traffic_used=0 AND k.traffic_updated_at IS NULL AND k.panel_last_activity_at IS NULL
        AND NOT EXISTS(SELECT 1 FROM rust_detached_keys WHERE key_id=k.id)
        AND NOT EXISTS(SELECT 1 FROM rust_traffic_offsets WHERE key_id=k.id)
        AND NOT EXISTS(SELECT 1 FROM key_operation_log WHERE vpn_key_id=k.id)
        AND NOT EXISTS(SELECT 1 FROM payments r WHERE r.vpn_key_id=k.id AND r.id<>p.id AND r.status IN ('paid','pending'))
        AND NOT EXISTS(SELECT 1 FROM account_operations o WHERE o.user_id=k.user_id
            AND o.kind IN ('key.configure','key.replace','key.delete') AND o.result_json IS NOT NULL
            AND json_extract(o.request_json,'$.inputs.key_id')=k.id)",[kid])?;
    Ok(v["period_days"].as_i64())
}

fn check_record<'a>(record: &'a Value, email: &str, sub: &str) -> Result<&'a Value> {
    let client = Panel::client(record);
    require(
        !sub.is_empty()
            && client["email"] == email
            && client["subId"] == sub
            && panel::truth(&client["enable"]),
        UNAVAILABLE,
    )?;
    Ok(client)
}

pub fn verify(k: &Value, record: &Value) -> Result<()> {
    let client = check_record(record, s(&k["panel_email"]), s(&k["sub_id"]))?;
    let expiry = client["expiryTime"].as_i64().ok_or(Fault(UNAVAILABLE))?;
    require(
        !api::devices_expired(k)
            && !Panel::ids(record).is_empty()
            && (expiry <= 0 || expiry > now() * 1000),
        UNAVAILABLE,
    )
}

pub async fn provision(
    panel: &Panel,
    request: &Value,
    key: &mut Value,
    days: i64,
) -> Result<Value> {
    let (email, sub) = (s(&request["email"]), s(&request["sub"]));
    // A previous POST may have succeeded before a timeout or process restart.
    // The durable operation owns both identifiers. Never overwrite another client.
    let existing = panel.record(email).await?;
    let client = if existing.is_null() {
        let term = days
            .checked_mul(86400)
            .and_then(|d| now().checked_add(d))
            .ok_or(Fault(BLOCKED))?;
        key["deadline"] = if days > 0 { json!(term) } else { Value::Null };
        panel
            .add(email, sub, key, n(&request["tg"]), request["hwid"] == true)
            .await?
    } else {
        let client = check_record(&existing, email, sub)?;
        let targets = panel::targets(&panel.server, &panel.inbounds().await?)?;
        require(!targets.is_empty(), UNAVAILABLE)?;
        if targets != Panel::ids(&existing) {
            panel.sync(email, sub).await?;
        }
        client.clone()
    };
    let expiry = client["expiryTime"].as_i64().ok_or(Fault(UNAVAILABLE))?;
    let delay = n(&key["first_use_duration_ms"]);
    require(
        if delay > 0 {
            expiry == -delay || expiry > 0
        } else if days > 0 {
            expiry > 0
        } else {
            expiry == 0
        },
        UNAVAILABLE,
    )?;
    Ok(client)
}

// Called inside the same transaction that binds the verified client to the key.
pub fn finish(c: &Connection, uid: i64, kid: i64, expiry: i64) -> Result<()> {
    c.execute("UPDATE vpn_keys SET expires_at=CASE WHEN ?1>0 THEN datetime(?1/1000,'unixepoch') END WHERE id=?2 AND user_id=?3",[expiry,kid,uid])?;
    require(
        c.execute(
            "UPDATE payments SET fulfillment_status='completed',fulfilled_at=CURRENT_TIMESTAMP
        WHERE vpn_key_id=?1 AND user_id=?2 AND purpose='trial' AND status='paid'
        AND id IN(SELECT payment_id FROM trial_activations WHERE vpn_key_id=?1 AND user_id=?2)",
            [kid, uid],
        )? == 1,
        BLOCKED,
    )?;
    c.execute("UPDATE users SET used_trial=1 WHERE id=?", [uid])?;
    Ok(())
}

async fn resume(app: &App, uid: i64, kid: i64) -> Result<()> {
    let (details, idem) = db::run(&app.db, move |c| {
        let k = api::owned(c, uid, kid)?;
        require(unissued(c, kid)?.is_some(), BLOCKED)?;
        let servers = api::servers(c, n(&k["group_id"]))?;
        let prior = one(
            c,
            "SELECT idempotency_key,request_json FROM account_operations
            WHERE user_id=? AND kind='key.configure' AND result_json IS NULL
            AND json_extract(request_json,'$.inputs.key_id')=?",
            [uid, kid],
        )?;
        if !prior.is_null() {
            let req: Value = serde_json::from_str(s(&prior["request_json"]))?;
            return Ok((
                req["inputs"]["details"].clone(),
                s(&prior["idempotency_key"]).to_owned(),
            ));
        }
        require(servers.len() == 1, "server_unavailable")?;
        Ok((
            json!({"server_id":servers[0]["id"]}),
            format!("trial-{kid}"),
        ))
    })
    .await?;
    keys::mutate(app, uid, kid, "configure", details, idem).await?;
    Ok(())
}

pub async fn recover(app: &App) -> Result<()> {
    // Operations with durable inputs are replayed by jobs::recover_keys. Fill the
    // gap between committing a reservation and starting its first configuration.
    let candidates=db::run(&app.db,|c|rows(c,"SELECT k.id,k.user_id FROM trial_activations a
        JOIN vpn_keys k ON k.id=a.vpn_key_id JOIN payments p ON p.id=a.payment_id
        WHERE k.server_id IS NULL AND k.sub_id IS NULL AND k.panel_email IS NULL
        AND (p.fulfillment_status='pending' OR a.activated_at>=datetime('now','-2 days'))
        AND NOT EXISTS(SELECT 1 FROM account_operations o WHERE o.user_id=k.user_id
            AND o.kind LIKE 'key.%' AND o.result_json IS NULL AND json_extract(o.request_json,'$.inputs.key_id')=k.id)",[])).await?;
    for item in candidates {
        let kid = n(&item["id"]);
        let uid = n(&item["user_id"]);
        let eligible = db::run(&app.db, move |c| {
            let k = api::owned(c, uid, kid)?;
            Ok(unissued(c, kid)?.is_some() && api::servers(c, n(&k["group_id"]))?.len() == 1)
        })
        .await;
        if matches!(eligible, Ok(true)) && resume(app, uid, kid).await.is_err() {
            tracing::warn!(key_id = kid, "trial configuration deferred");
        }
    }
    Ok(())
}

pub fn repairable(k: &Value, v: &Value) -> bool {
    k["is_trial"] == 1
        && k["is_banned"] != 1
        && k["panel_term_enabled"] != 0
        && (n(&k["traffic_limit"]) == 0 || n(&k["traffic_limit"]) > n(&k["traffic_used"]))
        && (v["awaiting_activation"] == true
            || (v["access_status"] == "ready"
                && matches!(
                    s(&v["state"]),
                    "active" | "awaiting_first_use" | "state_unavailable"
                )
                && !api::devices_expired(k)))
}

// Explicit admin action. A missing record is different from a disabled client,
// a renamed client, an API failure, or removal after expiration.
pub async fn repair(app: &App, uid: i64, kid: i64) -> Result<&'static str> {
    require(!app.cfg.free(), BLOCKED)?;
    let guard = keys::lock(uid).lock().await;
    let (mut k,unbound,tg,hwid)=db::run(&app.db,move|c|{
        let k=api::owned(c,uid,kid)?;
        let v=api::summary(c,uid,kid)?;
        require(repairable(&k,&v),BLOCKED)?;
        let unbound=v["awaiting_activation"]==true;
        if !unbound {
            require(lifecycle::available(c,kid)? && v["servers"].as_array().is_some_and(|items|items.iter().any(|srv|srv["id"]==k["server_id"])),BLOCKED)?;
            let origin=one(c,"SELECT 1 FROM account_operations WHERE user_id=? AND kind IN('key.configure','key.replace')
                AND json_extract(request_json,'$.inputs.key_id')=? AND json_extract(request_json,'$.email')=?
                AND json_extract(request_json,'$.sub')=? AND json_extract(request_json,'$.inputs.details.server_id')=?
                AND json_extract(result_json,'$.state')='ready'",params![uid,kid,s(&k["panel_email"]),s(&k["sub_id"]),n(&k["server_id"])])?;
            require(!origin.is_null(),BLOCKED)?;
        }
        let tg=n(&one(c,"SELECT telegram_id FROM users WHERE id=?",[uid])?["telegram_id"]);
        Ok((k,unbound,tg,setting(c,"device_limit_mode")?=="hwid"))
    }).await?;
    if unbound {
        drop(guard);
        resume(app, uid, kid).await?;
        return Ok("✅ Выдача пробной подписки завершена.");
    }
    let panel = keys::connect(app, &k).await?;
    let email = s(&k["panel_email"]).to_owned();
    let sub = s(&k["sub_id"]).to_owned();
    let record = panel.record(&email).await?;
    if !record.is_null() {
        verify(&k, &record)?;
        panel.refresh(app, &k).await?;
        return Ok("✅ Клиент уже есть в 3x-ui. Данные обновлены.");
    }
    let inventory = panel_sync::inventory(&panel).await?;
    require(
        !inventory.contains_key(&email) && !inventory.values().any(|item| item["subId"] == sub),
        "panel_identity_changed",
    )?;
    let limit = n(&k["traffic_limit"]);
    let used = n(&k["traffic_used"]);
    let first = n(&k["first_use_duration_ms"]);
    let expiry = if first > 0 {
        n(&k["panel_term_expiry_ms"])
    } else {
        n(&k["deadline"]) * 1000
    };
    require(
        if first > 0 && expiry <= 0 {
            expiry == -first && used == 0 && k["panel_last_activity_at"].is_null()
        } else {
            expiry == 0 || expiry > now() * 1000
        },
        BLOCKED,
    )?;
    k["traffic_limit_override"] = json!(if limit > 0 { limit - used } else { 0 });
    let client = panel.add(&email, &sub, &k, tg, hwid).await?;
    require(client["expiryTime"] == expiry, UNAVAILABLE)?;
    db::run(&app.db,move|c|{
        let tx=c.transaction()?;
        require(tx.execute("UPDATE vpn_keys SET panel_term_enabled=1,panel_term_checked_at=unixepoch(),panel_term_expiry_ms=?
            WHERE id=? AND user_id=? AND sub_id=? AND panel_email=? AND server_id=? AND traffic_used=? AND traffic_limit=?",
            params![expiry,kid,uid,sub,email,n(&k["server_id"]),used,limit])?==1,"conflict")?;
        tx.execute("INSERT OR REPLACE INTO rust_traffic_offsets(key_id,sub_id,carried) VALUES(?,?,?)",params![kid,sub,used])?;
        tx.commit()?;
        Ok(())
    }).await?;
    Ok("✅ Клиент восстановлен в 3x-ui. Ссылка и срок сохранены.")
}
