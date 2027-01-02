use crate::*;
use panel::Panel;
use tokio::sync::Mutex;
static LOCKS: [Mutex<()>; 128] = [const { Mutex::const_new(()) }; 128];
pub fn lock(user: i64) -> &'static Mutex<()> {
    &LOCKS[user as usize % LOCKS.len()]
}
pub fn order_id(mut id: i64) -> String {
    let mut digits = vec![];
    while id > 0 {
        digits.push(
            b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"[(id % 62) as usize]
                as char,
        );
        id /= 62;
    }
    format!("00{}", digits.into_iter().rev().collect::<String>())
}
pub fn validate_idem(v: &str) -> Result<()> {
    require(
        (1..=128).contains(&v.len())
            && v.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b)),
        "invalid_request",
    )
}
pub fn pending_purchase(c: &Connection, uid: i64) -> Result<String> {
    Ok(s(&one(c,"SELECT order_id FROM payments WHERE user_id=? AND purpose='key_purchase' AND status='pending' ORDER BY id DESC LIMIT 1",[uid])?["order_id"]).to_owned())
}
pub fn available(c: &Connection, uid: i64) -> Result<bool> {
    Ok(
        one(c, "SELECT id FROM vpn_keys WHERE user_id=? LIMIT 1", [uid])?.is_null()
            && pending_purchase(c, uid)?.is_empty(),
    )
}
pub fn draft(c: &Connection, uid: i64, tariff: &Value) -> Result<i64> {
    require(available(c, uid)?, "action_unavailable")?;
    issue(c, uid, tariff)
}
// Only fulfillment can consume the pending purchase reserved by payment::create.
pub(crate) fn issue(c: &Connection, uid: i64, tariff: &Value) -> Result<i64> {
    require(
        one(c, "SELECT id FROM vpn_keys WHERE user_id=? LIMIT 1", [uid])?.is_null(),
        "action_unavailable",
    )?;
    let value = tariff["duration_value"]
        .as_i64()
        .unwrap_or(n(&tariff["duration_days"]));
    let unit = s(&tariff["duration_unit"]);
    let delay = if value > 0 && (unit == "hour" || tariff["activation_mode"] == "first_use") {
        Some(
            value
                .checked_mul(match unit {
                    "hour" => 3600000,
                    "month" => 2592000000,
                    _ => 86400000,
                })
                .context("duration")?,
        )
    } else {
        None
    };
    let days = n(&tariff["duration_days"]);
    let traffic = (tariff["traffic_limit_gb"].as_f64().unwrap_or(0.0) * 1073741824.) as i64;
    let number:i64=c.query_row("UPDATE users SET last_key_number=coalesce(last_key_number,0)+1 WHERE id=? AND is_banned=0 AND merged_into_user_id IS NULL AND deletion_pending=0 RETURNING last_key_number",[uid],|r|r.get(0))?;
    let name = format!("{} {number}", setting(c, "key_name_prefix")?);
    c.execute("INSERT INTO vpn_keys(user_id,tariff_id,custom_name,expires_at,traffic_limit,first_use_duration_ms) VALUES(?,?,?,CASE WHEN ?=0 OR ? IS NOT NULL THEN NULL ELSE datetime('now','+'||?||' days') END,?,?)",params![uid,n(&tariff["id"]),name,days,delay,days,traffic,delay])?;
    Ok(c.last_insert_rowid())
}
fn has_room(c: &Connection, sid: i64, uid: i64) -> Result<bool> {
    let cap=one(c,"SELECT max_users,
            (SELECT count(DISTINCT user_id) FROM vpn_keys WHERE server_id=?1 AND (expires_at IS NULL OR datetime(expires_at)>CURRENT_TIMESTAMP) AND user_id<>?2)
            + (SELECT count(DISTINCT user_id) FROM server_capacity_reservations WHERE server_id=?1 AND user_id<>?2) AS occupied
        FROM servers WHERE id=?1",[sid,uid])?;
    Ok(!cap.is_null() && (n(&cap["max_users"]) == 0 || n(&cap["max_users"]) > n(&cap["occupied"])))
}

pub fn trial(c: &mut Connection, uid: i64, oid: i64, idem: &str, source: &str) -> Result<Value> {
    validate_idem(idem)?;
    let tx = c.transaction()?;
    let fingerprint = digest(format!("{{\"offer_id\": {oid}}}"));
    let old = one(
        &tx,
        "SELECT id,fingerprint,result_json FROM account_operations WHERE user_id=? AND kind='trial.activate' AND idempotency_key=?",
        params![uid, idem],
    )?;
    if !old.is_null() {
        require(old["fingerprint"] == fingerprint, "idempotency_conflict")?;
        let mut v: Value = serde_json::from_str(s(&old["result_json"]))?;
        v["operation_id"] = old["id"].clone();
        return Ok(v);
    }
    let item = api::offers(&tx, uid)?
        .into_iter()
        .find(|o| o["offer"]["offer_id"] == oid)
        .ok_or(Fault("offer_not_found"))?;
    let op = token(24);
    let mut result = json!({"ok":false,"scope":item["scope"],"reason":item["reason"]});
    if item["eligible"] == true {
        let tid = n(&item["offer"]["tariff_id"]);
        let t = one(
            &tx,
            "SELECT * FROM tariffs WHERE id=? AND is_deleted=0 AND system_type IS NULL",
            [tid],
        )?;
        require(!t.is_null(), "tariff_unavailable")?;
        let servers = api::servers(&tx, n(&t["group_id"]))?;
        let mut available = false;
        for server in &servers {
            if has_room(&tx, n(&server["id"]), uid)? {
                available = true;
                break;
            }
        }
        require(available, "panel_unavailable")?;
        let kid = draft(&tx, uid, &t)?;
        // Reserve once. Do not spend the trial term while 3x-ui is unavailable.
        tx.execute("UPDATE vpn_keys SET expires_at=NULL WHERE id=?", [kid])?;
        tx.execute("INSERT INTO payments(user_id,tariff_id,order_id,payment_type,vpn_key_id,period_days,status,purpose,base_currency,fulfillment_status,fulfilled_at) VALUES(?,?,'trial-pending','trial',?,?,'paid','trial',?,'pending',NULL)",params![uid,tid,kid,n(&t["duration_days"]),setting(&tx,"base_currency")?])?;
        let pid = tx.last_insert_rowid();
        let order = order_id(pid);
        tx.execute(
            "UPDATE payments SET order_id=?,created_at=CURRENT_TIMESTAMP WHERE id=?",
            params![order, pid],
        )?;
        tx.execute("INSERT INTO trial_activations(user_id,offer_id,tariff_id,group_id,vpn_key_id,payment_id) VALUES(?,?,?,?,?,?)",[uid,oid,tid,n(&t["group_id"]),kid,pid])?;
        result = json!({"ok":true,"key_id":kid,"order_id":order});
    }
    tx.execute("INSERT INTO account_operations(id,user_id,kind,idempotency_key,fingerprint,request_json,result_json,order_id,created_at,completed_at) VALUES(?,?,'trial.activate',?,?,?,?,?,unixepoch(),unixepoch())",params![op,uid,idem,fingerprint,json!({"inputs":{"offer_id":oid},"source":source}).to_string(),result.to_string(),result["order_id"].as_str()])?;
    tx.commit()?;
    result["operation_id"] = op.into();
    Ok(result)
}
pub async fn activate(
    app: &App,
    uid: i64,
    oid: i64,
    idem: String,
    source: String,
) -> Result<Value> {
    let mut result = db::run(&app.db, move |c| trial(c, uid, oid, &idem, &source)).await?;
    if result["ok"] == true {
        let kid = n(&result["key_id"]);
        let k = db::run(&app.db, move |c| api::summary(c, uid, kid)).await?;
        let servers = k["servers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| n(&x["id"]))
            .collect::<Vec<_>>();
        let state = if k["access_status"] == "ready" {
            "ready"
        } else if servers.is_empty() {
            result["ok"] = json!(false);
            result["reason"] = json!("panel_unavailable");
            "retryable_failure"
        } else if servers.len() > 1 {
            "awaiting_server"
        } else {
            match mutate(
                app,
                uid,
                kid,
                "configure",
                json!({"server_id":servers[0]}),
                format!("trial-{kid}"),
            )
            .await
            {
                Ok(_) => "ready",
                Err(_) => {
                    let current = db::run(&app.db, move |c| api::summary(c, uid, kid)).await?;
                    if current["access_status"] == "ready" {
                        "ready"
                    } else {
                        result["ok"] = json!(false);
                        result["reason"] = json!("panel_unavailable");
                        "retryable_failure"
                    }
                }
            }
        };
        result["state"] = json!(state);
        result["server_ids"] = json!(servers);
        result["composition"] = Value::Null;
    }
    Ok(result)
}
pub async fn read(app: &App, uid: i64, kid: i64, action: &str) -> Result<Value> {
    let k = db::run(&app.db, move |c| api::owned(c, uid, kid)).await?;
    if action == "summary" {
        if n(&k["first_use_duration_ms"]) > 0
            && n(&k["server_id"]) > 0
            && let Ok(panel) = connect(app, &k).await
        {
            let _ = panel.refresh(app, &k).await;
        }
        return db::run(&app.db, move |c| api::summary(c, uid, kid)).await;
    }
    if action == "devices" {
        let summary = db::run(&app.db, move |c| api::summary(c, uid, kid)).await?;
        if api::devices_expired(&k) {
            return Ok(json!({"devices":[],"expired":true,
                "can_renew":summary["actions"]["key.renew.start"]["allowed"]==true}));
        }
        require(summary["devices_available"] == true, "action_unavailable")?;
    }
    let panel = connect(app, &k).await?;
    match action {
        "access" => {
            if k["is_trial"] == 1 {
                trials::verify(&k, &panel.record(s(&k["panel_email"])).await?)?;
            }
            let format = db::run(&app.db, |c| subscriptions::Format::current(c)).await?;
            let url = panel.subscription(s(&k["sub_id"]), format).await?;
            let mut result = json!({"subscription_id":kid,"url":url});
            if !app.origin.is_empty() {
                result["client_import_url"] = json!(imports::link(app, &url)?);
            }
            Ok(result)
        }
        "devices" => panel.devices(s(&k["panel_email"]), None).await,
        _ => bail!(Fault("route_not_found")),
    }
}
pub async fn connect(app: &App, k: &Value) -> Result<Panel> {
    let sid = n(&k["server_id"]);
    require(sid > 0, "action_unavailable")?;
    Panel::connect(app, panel::server(app, sid).await?).await
}
fn complete(c: &Connection, op: &str, mut result: Value) -> Result<Value> {
    c.execute("UPDATE account_operations SET result_json=?,completed_at=unixepoch(),last_error_code=NULL WHERE id=?",[&result.to_string(),op])?;
    c.execute(
        "DELETE FROM server_capacity_reservations WHERE token=?",
        [op],
    )?;
    result["operation_id"] = json!(op);
    Ok(result)
}
pub async fn mutate(
    app: &App,
    uid: i64,
    kid: i64,
    action: &str,
    b: Value,
    idem: String,
) -> Result<Value> {
    validate_idem(&idem)?;
    let _guard = lock(uid).lock().await;
    require(
        matches!(
            action,
            "rename" | "delete" | "replace" | "configure" | "device"
        ),
        "invalid_request",
    )?;
    if action == "replace" {
        let retry = idem.clone();
        let key=db::run(&app.db,move|c|{
            if !one(c,"SELECT id FROM account_operations WHERE kind='key.replace' AND user_id=? AND idempotency_key=?",params![uid,retry])?.is_null(){return Ok(Value::Null)}
            api::owned(c,uid,kid)
        }).await?;
        if n(&key["server_id"]) > 0
            && (n(&key["traffic_limit"]) > 0 || n(&key["first_use_duration_ms"]) > 0)
        {
            let panel = connect(app, &key).await?;
            let fresh = traffic::snapshot(&panel, app, &key).await?;
            require(fresh || n(&key["traffic_limit"]) == 0, "panel_unavailable")?;
        }
    }
    let act = action.to_owned();
    let sid = n(&b["server_id"]);
    let kind = format!("key.{act}");
    let fp = digest(json!({"key_id":kid,"body":b}).to_string());
    let data = b.clone();
    let (op,request,prev)=db::run(&app.db,move|c|{
        let tx=c.transaction()?;
        let prior=one(&tx,"SELECT * FROM account_operations WHERE kind=? AND user_id=? AND idempotency_key=?",params![kind,uid,idem])?;
        if !prior.is_null(){
            require(prior["fingerprint"]==fp,"idempotency_conflict")?;
            let prev=if prior["result_json"].is_null(){Value::Null}else{serde_json::from_str(s(&prior["result_json"]))?};
            return Ok((s(&prior["id"]).to_owned(),serde_json::from_str(s(&prior["request_json"]))?,prev))
        }
        let k=api::owned(&tx,uid,kid)?;
        let summary=api::summary(&tx,uid,kid)?;
        let role=match act.as_str(){"delete"=>"key.delete".to_owned(),"device"=>"".to_owned(),_=>format!("key.{act}.start")};
        if act=="configure" && edition::free(&tx)? && k["server_id"].is_i64() && !s(&k["sub_id"]).is_empty(){
            return Ok((String::new(), Value::Null,json!({"key_id":kid,"state":"ready"})))
        }
        require(if act=="device"{summary["devices_available"]==true}else{summary["actions"][role]["allowed"]==true},"action_unavailable")?;
        let op=token(24);
        let mut request=json!({"inputs":{"key_id":kid,"details":data}});
        if matches!(act.as_str(),"configure"|"replace"){
            require(summary["servers"].as_array().unwrap().iter().any(|v|v["id"]==sid),"server_unavailable")?;
            require(has_room(&tx,sid,uid)?, "server_full")?;
            tx.execute("INSERT INTO server_capacity_reservations(server_id,user_id,token) VALUES(?,?,?)",params![sid,uid,op])?;
            let user=one(&tx,"SELECT telegram_id,username FROM users WHERE id=?",[uid])?;
            let prefix=if edition::free(&tx)?{format!("free_wtpn_{}_{uid}",setting(&tx,"client_namespace")?)}else if user["telegram_id"].is_null(){format!("site_{uid}")}else{format!("user_{}",user["username"].as_str().map(str::to_string).unwrap_or_else(||n(&user["telegram_id"]).to_string()))};
            request["email"]=json!(format!("{prefix}_{}",&uuid::Uuid::new_v4().simple().to_string()[..10]));
            request["sub"]=json!(uuid::Uuid::new_v4().simple().to_string());
            request["tg"]=user["telegram_id"].clone();
            request["hwid"]=json!(setting(&tx,"device_limit_mode")?=="hwid");
            request["old_server"]=k["server_id"].clone();
            request["old_email"]=k["panel_email"].clone();
            request["old_sub"]=k["sub_id"].clone();
        }
        if act=="replace" && edition::free(&tx)?{tx.execute("UPDATE free_keys SET replaced=unixepoch() WHERE key_id=?",[kid])?;}
        tx.execute("INSERT INTO account_operations(id,user_id,kind,idempotency_key,fingerprint,request_json,created_at) VALUES(?,?,?,?,?,?,unixepoch())",params![op,uid,kind,idem,fp,request.to_string()])?;
        // Delete locally in the same transaction that checked ownership and state.
        // An import cannot reattach this key between authorization and deletion.
        if act=="delete" && k["server_id"].is_null(){
            lifecycle::forget(&tx,uid,kid)?;
            let result=complete(&tx,&op,json!({"key_id":kid,"state":"completed","deleted":true}))?;
            tx.commit()?;return Ok((op,request,result))
        }
        if act=="rename"{
            let name=s(&data["name"]).trim();
            require((1..=30).contains(&name.chars().count())&&!name.contains(char::is_control),"invalid_request")?;
            tx.execute("UPDATE vpn_keys SET custom_name=? WHERE id=? AND user_id=?",params![name,kid,uid])?;
            let result=complete(&tx,&op,json!({"key_id":kid,"state":"completed"}))?;
            tx.commit()?;return Ok((op,request,result))
        }
        tx.commit()?;Ok((op,request,Value::Null))
    }).await?;
    if !prev.is_null() {
        let mut v = prev;
        v["operation_id"] = json!(op);
        return Ok(v);
    }
    let configure = action == "configure";
    let (mut key, trial_days) = db::run(&app.db, move |c| {
        let k = api::owned(c, uid, kid)?;
        let trial = if configure && k["is_trial"] == 1 && k["server_id"].is_null() {
            let days = trials::unissued(c, kid)?;
            if days.is_some() {
                require(
                    api::servers(c, n(&k["group_id"]))?
                        .iter()
                        .any(|v| v["id"] == sid),
                    "server_unavailable",
                )?;
            } else {
                require(
                    !one(c, "SELECT 1 FROM rust_detached_keys WHERE key_id=?", [kid])?.is_null(),
                    "action_unavailable",
                )?;
            }
            days
        } else {
            None
        };
        Ok((k, trial))
    })
    .await?;
    let mut state = json!({"key_id":kid,"state":"completed"});
    let delete = action == "delete";
    if delete {
        if n(&key["server_id"]) > 0 {
            connect(app, &key)
                .await?
                .remove(s(&key["panel_email"]), s(&key["sub_id"]))
                .await?;
        }
        state["deleted"] = json!(true);
    } else if action == "device" {
        require(!api::devices_expired(&key), "action_unavailable")?;
        let panel = connect(app, &key).await?;
        if app.cfg.free() {
            let row = panel.record(s(&key["panel_email"])).await?;
            require(
                Panel::client(&row)["subId"] == key["sub_id"] && !s(&key["sub_id"]).is_empty(),
                "panel_identity_changed",
            )?;
        }
        panel
            .devices(s(&key["panel_email"]), Some(n(&b["device"])))
            .await?;
        state["deleted"] = json!(true);
    } else {
        let dest = panel::server(app, sid).await?;
        require(dest["is_active"] == 1, "server_unavailable")?;
        let panel = Panel::connect(app, dest).await?;
        let (email, sub) = (s(&request["email"]), s(&request["sub"]));
        if key["sub_id"] != sub {
            require(key["sub_id"] == request["old_sub"], "idempotency_conflict")?;
            if n(&key["traffic_limit"]) > 0 && (action == "replace" || n(&key["traffic_used"]) > 0)
            {
                let remaining = n(&key["traffic_limit"]) - n(&key["traffic_used"]);
                require(remaining > 0, "action_unavailable")?;
                key["traffic_limit_override"] = json!(remaining);
            }
            let client = if let Some(days) = trial_days {
                trials::provision(&panel, &request, &mut key, days).await?
            } else {
                panel
                    .add(email, sub, &key, n(&request["tg"]), request["hwid"] == true)
                    .await?
            };
            let new = request.clone();
            db::run(&app.db,move|c|{
                let tx=c.transaction()?;
                require(tx.execute("UPDATE vpn_keys SET server_id=?,panel_email=?,sub_id=?,panel_term_expiry_ms=?,panel_term_enabled=1,panel_term_checked_at=unixepoch() WHERE id=? AND user_id=? AND sub_id IS ?",params![sid,s(&new["email"]),s(&new["sub"]),n(&client["expiryTime"]),kid,uid,new["old_sub"].as_str()])?==1,"idempotency_conflict")?;
                if trial_days.is_some() {
                    trials::finish(&tx,uid,kid,n(&client["expiryTime"]))?;
                }
                tx.execute("INSERT OR REPLACE INTO rust_traffic_offsets(key_id,sub_id,carried) SELECT id,sub_id,coalesce(traffic_used,0) FROM vpn_keys WHERE id=?",[kid])?;
                tx.commit()?;
                Ok(())
            }).await?;
        }
        if n(&request["old_server"]) > 0 {
            let old = panel::server(app, n(&request["old_server"])).await?;
            Panel::connect(app, old)
                .await?
                .remove(s(&request["old_email"]), s(&request["old_sub"]))
                .await?;
        }
        state["state"] = json!("ready");
    }
    db::run(&app.db, move |c| {
        let tx = c.transaction()?;
        if delete {
            lifecycle::forget(&tx, uid, kid)?;
        }
        let result = complete(&tx, &op, state)?;
        tx.commit()?;
        Ok(result)
    })
    .await
}
#[test]
fn single_trial() -> Result<()> {
    let mut c = db::open(Path::new(":memory:"), "ru")?;
    let uid = db::user(&c, &Value::Null, "")?;
    c.execute("INSERT INTO tariffs(name,duration_days,duration_value,duration_unit,group_id,price_minor) VALUES('Trial',1,3,'hour',1,100)",[])?;
    c.execute(
        "UPDATE trial_offers SET tariff_id=2,is_enabled=1 WHERE id=1",
        [],
    )?;
    assert!(trial(&mut c, uid, 1, "req", "site").is_err());
    assert!(available(&c, uid)?);
    c.execute("INSERT INTO servers(name,host,port,web_base_path,login,password,protocol) VALUES('Local','127.0.0.1',1,'/qa/','','','http')",[])?;
    c.execute("INSERT INTO server_groups VALUES(1,1)", [])?;
    let a = trial(&mut c, uid, 1, "req", "site")?;
    assert_eq!(a, trial(&mut c, uid, 1, "req", "site")?);
    assert_eq!(trial(&mut c, uid, 1, "other", "site")?["ok"], false);
    assert!(trial(&mut c, uid, 2, "req", "site").is_err());
    let kid = n(&a["key_id"]);
    let v = api::summary(&c, uid, kid)?;
    assert_eq!(v["first_use_duration_ms"], 10800000);
    assert_eq!(v["access_status"], "pending");
    assert_eq!(v["state"], "unconfigured");
    assert!(api::owned(&c, uid + 1, kid).is_err());
    db::check(&c)
}
