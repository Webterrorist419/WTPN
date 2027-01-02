use crate::*;
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;
use tokio::sync::Mutex;
pub type Dialogs = Mutex<HashMap<i64, (i64, Value)>>;
pub async fn remember(app: &App, chat: i64, v: Value) {
    let mut map = app.dialogs.lock().await;
    map.retain(|_, (expiry, _)| *expiry >= now());
    map.insert(chat, (now() + 900, v));
}
pub async fn call(app: &App, method: &str, data: Value) -> Result<Value> {
    for base in &app.cfg.telegram_api {
        let result = app
            .http
            .post(format!(
                "{}/bot{}/{method}",
                base.trim_end_matches('/'),
                app.cfg.bot_token
            ))
            .json(&data)
            .send()
            .await;
        let Ok(res) = result else { continue };
        let Ok(value) = res.json::<Value>().await else {
            continue;
        };
        if value["ok"] == true {
            return Ok(value["result"].clone());
        }
        if value["error_code"] == 429 {
            tokio::time::sleep(Duration::from_secs(
                n(&value["parameters"]["retry_after"]).clamp(1, 60) as u64,
            ))
            .await;
        }
        if s(&value["description"]).contains("message is not modified") {
            return Ok(json!(true));
        }
        if value["error_code"] == 403 {
            bail!(Fault("bot_blocked"))
        }
        if n(&value["error_code"]) < 500 {
            break;
        }
    }
    bail!(Fault("telegram_unavailable"))
}
fn qr(content: &str) -> Result<Vec<u8>> {
    let code = qrcode::QrCode::new(content)?;
    let size = (code.width() + 8) * 8;
    let mut pixels = vec![255; size * size];
    for y in 0..code.width() {
        for x in 0..code.width() {
            if code[(x, y)] == qrcode::Color::Dark {
                for row in 0..8 {
                    let i = ((y + 4) * 8 + row) * size + (x + 4) * 8;
                    pixels[i..i + 8].fill(0);
                }
            }
        }
    }
    let mut data = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut data, size as u32, size as u32);
        enc.set_color(png::ColorType::Grayscale);
        enc.write_header()?.write_image_data(&pixels)?;
    }
    Ok(data)
}
pub fn btn(label: &str, data: &str) -> Value {
    json!({"text":label,"callback_data":data})
}
pub fn page(text: &str, kb: Vec<Vec<Value>>) -> Value {
    json!({"text":text,"parse_mode":"HTML","link_preview_options":{"is_disabled":true},"reply_markup":{"inline_keyboard":kb}})
}
pub async fn deliver(app: &App, chat: i64, mid: i64, mut v: Value) -> Result<()> {
    v["chat_id"] = json!(chat);
    if app.cfg.free() {
        edition::filter(&mut v);
    }
    if let Some(raw) = v["qr"].as_str() {
        let photo = qr(raw)?;
        let form = reqwest::multipart::Form::new()
            .text("chat_id", chat.to_string())
            .text("caption", s(&v["text"]).to_owned())
            .text("parse_mode", "HTML")
            .text("reply_markup", v["reply_markup"].to_string())
            .part(
                "photo",
                reqwest::multipart::Part::bytes(photo)
                    .file_name("subscription.png")
                    .mime_str("image/png")?,
            );
        let res = app
            .http
            .post(format!(
                "{}/bot{}/sendPhoto",
                app.cfg.telegram_api[0].trim_end_matches('/'),
                app.cfg.bot_token
            ))
            .multipart(form)
            .send()
            .await?
            .json::<Value>()
            .await?;
        require(res["ok"] == true, "telegram_unavailable")?;
    } else if let Some(media) = v.get("media").cloned() {
        let target = s(&media["kind"]);
        let method = match target {
            "video" => "sendVideo",
            "animation" => "sendAnimation",
            "document" => "sendDocument",
            _ => "sendPhoto",
        };
        call(app,method,json!({"chat_id":chat,target:media["file"],"caption":v["text"],"parse_mode":"HTML","reply_markup":v["reply_markup"]})).await?;
    } else {
        if mid > 0 {
            v["message_id"] = json!(mid);
            if call(app, "editMessageText", v.clone()).await.is_ok() {
                return Ok(());
            }
            v.as_object_mut().unwrap().remove("message_id");
        }
        call(app, "sendMessage", v).await?;
    }
    Ok(())
}
pub async fn identify(app: &App) -> Result<()> {
    let me = call(app, "getMe", json!({})).await?;
    require(
        me["is_bot"] == true && n(&me["id"]) > 0,
        "telegram_unavailable",
    )?;
    db::run(&app.db, move |c| {
        set(c, "web_bot_id", &n(&me["id"]).to_string())?;
        set(c, "web_bot_username", s(&me["username"]))?;
        Ok(())
    })
    .await
}
pub async fn listen(app: App) {
    let mut offset = 0;
    loop {
        let result=call(&app,"getUpdates",json!({"limit":50,"timeout":25,"offset":offset,"allowed_updates":["message","callback_query","pre_checkout_query","my_chat_member"]})).await;
        let Ok(Value::Array(updates)) = result else {
            tracing::warn!("Telegram polling failed");
            tokio::time::sleep(Duration::from_secs(3)).await;
            continue;
        };
        let mut chats = BTreeMap::<i64, Vec<Value>>::new();
        for update in updates {
            offset = offset.max(n(&update["update_id"]) + 1);
            let owner = [
                "callback_query",
                "message",
                "pre_checkout_query",
                "my_chat_member",
            ]
            .iter()
            .find_map(|k| update[k]["from"]["id"].as_i64())
            .unwrap_or_default();
            if owner > 0 {
                chats.entry(owner).or_default().push(update);
            }
        }
        let mut tasks = tokio::task::JoinSet::new();
        for (chat, updates) in chats {
            let app = app.clone();
            tasks.spawn(async move {
                for update in updates {
                    if let Err(error) = handle(&app, chat, update).await {
                        let code = error
                            .downcast_ref::<Fault>()
                            .map_or("internal_error", |f| f.0);
                        tracing::warn!(code, "Telegram update failed");
                        if code == "bot_blocked" {
                            let _ = db::run(&app.db, move |c| {
                                c.execute(
                                    "UPDATE users SET is_bot_blocked=1 WHERE telegram_id=?",
                                    [chat],
                                )?;
                                Ok(())
                            })
                            .await;
                        } else if code != "access_denied" {
                            let text = s(&app.seed["page.action_unavailable.text"]);
                            let _ =
                                deliver(&app, chat, 0, page(text, vec![vec![home(&app)]])).await;
                        }
                    }
                }
            });
        }
        while tasks.join_next().await.is_some() {}
    }
}
pub fn home(app: &App) -> Value {
    btn(
        s(&app.seed["page.help.button.btn_back_main"]),
        "cmd_back_main",
    )
}
pub fn translate(app: &App, key: &str) -> String {
    app.admin[key].as_str().unwrap_or(key).to_owned()
}
pub async fn handle(app: &App, chat: i64, update: Value) -> Result<()> {
    let checkout = &update["pre_checkout_query"];
    if app.cfg.free() && (!checkout.is_null() || !update["message"]["successful_payment"].is_null())
    {
        return Ok(());
    }
    if !checkout.is_null() {
        let copy = checkout.clone();
        let ok = db::run(&app.db, move |c| invoice::check(c, chat, &copy, false))
            .await
            .is_ok();
        let mut answer = json!({"pre_checkout_query_id":checkout["id"],"ok":ok});
        if !ok {
            answer["error_message"] = app.seed["ui.payment.invoice.stale_error"].clone();
        }
        call(app, "answerPreCheckoutQuery", answer).await?;
        return Ok(());
    }
    if !update["my_chat_member"].is_null() {
        let blocked = update["my_chat_member"]["new_chat_member"]["status"] == "kicked";
        let target = n(&update["my_chat_member"]["chat"]["id"]);
        db::run(&app.db, move |c| {
            c.execute(
                "UPDATE users SET is_bot_blocked=? WHERE telegram_id=?",
                params![blocked, target],
            )?;
            Ok(())
        })
        .await?;
        return Ok(());
    }
    let cb = &update["callback_query"];
    let message = if cb.is_null() {
        &update["message"]
    } else {
        &cb["message"]
    };
    require(
        message["chat"]["id"] == chat && message["chat"]["type"] == "private",
        "access_denied",
    )?;
    let actor = if cb.is_null() {
        message["from"].clone()
    } else {
        cb["from"].clone()
    };
    let raw = s(&message["text"]);
    let args = raw.split_once(' ').map_or("", |x| x.1.trim());
    let mut command = if cb.is_null() {
        match raw
            .split_whitespace()
            .next()
            .unwrap_or("")
            .split('@')
            .next()
            .unwrap_or("")
        {
            "/start" => "cmd_back_main",
            "/help" => "cmd_help",
            "/id" => "cmd_show_id",
            "/profile" => "cmd_profile",
            "/admin" => "admin_panel",
            "/custom_reset" => "admin_reset",
            "/cancel" => "cmd_back_main",
            "/buy" => "cmd_buy",
            "/keys" | "/mykeys" | "/my_keys" => "cmd_my_keys",
            "/trial" => "cmd_trial",
            "/support" => "cmd_support",
            _ => "input",
        }
        .to_owned()
    } else {
        let _ = call(
            app,
            "answerCallbackQuery",
            json!({"callback_query_id":cb["id"]}),
        )
        .await;
        let remapped;
        match s(&cb["data"]) {
            "buy_key" => "cmd_buy",
            "my_keys" => "cmd_my_keys",
            "help" => "cmd_help",
            "start" => "cmd_back_main",
            "trial_subscription" => "cmd_trial",
            "referral_system" => "cmd_referral",
            "support_start" => "cmd_support",
            "route:profile" => "cmd_profile",
            "show_id" => "cmd_show_id",
            "balance_topup" => "cmd_balance_topup",
            old if old.starts_with("key_") && old.contains(':') => {
                let (action, id) = old.split_once(':').unwrap();
                let new = match action {
                    "key_show" => "key",
                    "key_devices" => "devices",
                    "key_renew" => "renew",
                    "key_replace" => "replace",
                    "key_rename" => "rename",
                    "key_delete" => "delete",
                    _ => action,
                };
                remapped = format!("{new}:{id}");
                &remapped
            }
            value => value,
        }
        .to_owned()
    };
    let mid = if cb.is_null() {
        0
    } else {
        n(&message["message_id"])
    };
    let start = cb.is_null() && command == "cmd_back_main";
    let keyboard =
        if cb.is_null() && (start || command == "input") && message["successful_payment"].is_null()
        {
            db::run(&app.db, |c| {
                Ok(controls::keyboard(&setting(c, "telegram_reply_keyboard")?).ok())
            })
            .await?
        } else {
            None
        };
    if command == "input"
        && let Some(kb) = &keyboard
        && let Some(action) = kb["labels"][raw.trim()].as_str()
    {
        command = action.to_owned();
    }
    let previous = app
        .dialogs
        .lock()
        .await
        .remove(&chat)
        .filter(|(until, _)| *until >= now())
        .map(|(_, data)| data)
        .unwrap_or_default();
    if command == "input" && !previous.is_null() {
        command = s(&previous["next"]).to_owned();
    }
    if command == "cmd_back_main" && args.starts_with("link_") {
        command = format!("link:inspect:{}", &args[5..]);
    }
    if command.starts_with("link:") {
        let view = links::telegram(app, actor, &command).await?;
        return deliver(app, chat, mid, view).await;
    }
    if app.cfg.free() {
        if !edition::allowed(&command) {
            command = "cmd_back_main".into();
        }
        if !app.admins().contains(&chat)
            && db::run(&app.db, |c| Ok(setting(c, "maintenance")? == "1")).await?
        {
            return deliver(
                app,
                chat,
                mid,
                page(s(&app.seed["free.maintenance"]), vec![]),
            )
            .await;
        }
    }
    let referral = if app.cfg.free() { "" } else { args }
        .strip_prefix("ref_")
        .unwrap_or_default()
        .to_string();
    let user = db::run(&app.db, move |c| {
        let uid = db::user(c, &actor, &referral)?;
        one(
            c,
            "SELECT * FROM users WHERE id=? AND deletion_pending=0 AND merged_into_user_id IS NULL",
            [uid],
        )
    })
    .await?;
    require(!user.is_null(), "access_denied")?;
    if user["is_banned"] == 1 {
        return deliver(
            app,
            chat,
            mid,
            page(s(&app.seed["page.access_blocked.text"]), vec![]),
        )
        .await;
    }
    let uid = n(&user["id"]);
    let idem = format!("tg-{}", n(&update["update_id"]));
    if start && let Some(mut keyboard) = keyboard {
        keyboard["message"]["chat_id"] = json!(chat);
        let _ = call(app, "sendMessage", keyboard["message"].take()).await;
    }
    if start && !app.cfg.free() {
        if let Some(raw) = args.strip_prefix("pr_") {
            let code = raw.to_owned();
            let result=db::run(&app.db,move|c|{
                let tx=c.transaction()?;
                let row=one(&tx,"SELECT id FROM promo_codes WHERE type='promo' AND code=? COLLATE NOCASE",[&code])?;
                if row.is_null(){return Ok(Value::Null)}
                let result=api::promo(&tx,uid,"activate",&code)?;
                if result["ok"]==true{
                    tx.execute("INSERT INTO promo_link_visits(promo_code_id,code,user_id,telegram_id,start_param) VALUES(?,?,?,?,?)",params![n(&row["id"]),code,uid,chat,format!("pr_{code}")])?;
                }
                tx.commit()?;Ok(result)
            }).await?;
            let page = if result["ok"] == true {
                "promo_link_saved"
            } else {
                "promo_unavailable"
            };
            return deliver(app, chat, mid, render(app, uid, page, result).await?).await;
        } else if args.starts_with("bill1-") {
            let _lock = keys::lock(uid).lock().await;
            let payload = args.to_owned();
            let order =
                db::run(&app.db, move |c| gateway::crypto_confirm(c, uid, &payload)).await?;
            command = format!("order:{order}");
        } else if let Some(id) = args.strip_prefix("payment_") {
            require(
                !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric()),
                "invalid_request",
            )?;
            command = format!("order:{id}");
        }
    }
    if !message["successful_payment"].is_null() {
        let data = message["successful_payment"].clone();
        let order = s(&data["invoice_payload"]).to_string();
        let _guard = keys::lock(uid).lock().await;
        db::run(&app.db, move |c| invoice::check(c, chat, &data, true)).await?;
        command = format!("order:{order}");
    }
    if !app.modules.is_empty()
        && (command == "input" && raw.starts_with('/') || command.starts_with("module:"))
        && let Some(view) = module_jobs::chat(app, uid, &command, raw, &idem).await?
    {
        return deliver(app, chat, mid, view).await;
    }
    if let Some((action, args)) = command.split_once(':')
        && matches!(action, "devices" | "device" | "unlink")
        && let Some(view) = expired_devices(app, uid, args).await?
    {
        return deliver(app, chat, mid, view).await;
    }
    let mut view = if command.starts_with("admin_") {
        require(app.admins().contains(&chat), "access_denied")?;
        admin::handle(app, chat, &command, message, previous).await?
    } else if command.starts_with("delete_ok:") {
        require(previous["confirm_delete"] == command, "action_unavailable")?;
        let key = n(&previous["kid"]);
        let deleted = keys::read(app, uid, key, "summary").await?;
        keys::mutate(app, uid, key, "delete", json!({}), idem).await?;
        render(app, uid, "my_keys_key_deleted", json!({"deleted": deleted})).await?
    } else if command.starts_with("extra:")
        || command.starts_with("charge:")
        || command.starts_with("device:")
        || command.starts_with("unlink:")
    {
        addons::handle(app, uid, chat, &command, previous, idem).await?
    } else {
        user_action(app, uid, chat, &command, message, idem).await?
    };
    if !view.is_null() {
        let notice = view.as_object_mut().and_then(|o| o.remove("_notice"));
        deliver(app, chat, mid, view).await?;
        if let Some(Value::String(id)) = notice {
            notices::ack(app, id).await?;
        }
    }
    Ok(())
}
// Inline keyboards outlive the subscription, including unlink confirmations.
async fn expired_devices(app: &App, uid: i64, args: &str) -> Result<Option<Value>> {
    let kid = args.split(':').next().unwrap_or_default().parse::<i64>()?;
    let renewal = db::run(&app.db, move |c| {
        let key = api::owned(c, uid, kid)?;
        if !api::devices_expired(&key) {
            return Ok(None);
        }
        let info = api::summary(c, uid, kid)?;
        Ok(Some(info["actions"]["key.renew.start"]["allowed"] == true))
    })
    .await?;
    let Some(can_renew) = renewal else {
        return Ok(None);
    };
    let mut rows = vec![];
    let message = if can_renew {
        rows.push(vec![btn(
            s(&app.seed["devices.renew"]),
            &format!("renew:{kid}"),
        )]);
        s(&app.seed["devices.expired"])
    } else {
        s(&app.seed["free.expired"])
    };
    rows.push(vec![btn(
        s(&app.seed["page.key_devices.button.btn_key_devices_back"]),
        &format!("key:{kid}"),
    )]);
    Ok(Some(page(message, rows)))
}

async fn user_action(
    app: &App,
    uid: i64,
    chat: i64,
    cmd: &str,
    message: &Value,
    idem: String,
) -> Result<Value> {
    if cmd == "free" && app.cfg.free() {
        return match edition::get(app, uid).await {
            Ok(_) => render(app, uid, "main", json!({})).await,
            Err(e) => Ok(page(
                match e.downcast_ref::<Fault>().map(|x| x.0) {
                    Some("issue_disabled") => s(&app.seed["free.paused"]),
                    Some("subscription_owned") => s(&app.seed["free.owned"]),
                    _ => s(&app.seed["access.unavailable"]),
                },
                vec![vec![btn(s(&app.seed["free.get"]), "free")], vec![home(app)]],
            )),
        };
    }
    let redirect;
    let cmd = if matches!(cmd, "cmd_my_keys" | "cmd_buy" | "page:my_keys") {
        let (keys, order) = db::run(&app.db, move |c| {
            Ok((
                rows(c, "SELECT id FROM vpn_keys WHERE user_id=? LIMIT 2", [uid])?,
                keys::pending_purchase(c, uid)?,
            ))
        })
        .await?;
        if keys.len() == 1 {
            redirect = format!("key:{}", keys[0]["id"]);
            &redirect
        } else if !keys.is_empty() {
            "cmd_my_keys"
        } else if !order.is_empty() {
            return checkout(app, uid, chat, &order, "read").await;
        } else {
            cmd
        }
    } else {
        cmd
    };
    let parts = cmd.split(':').collect::<Vec<_>>();
    let arg = |idx: usize| {
        parts
            .get(idx)
            .and_then(|i| i.parse::<i64>().ok())
            .unwrap_or_default()
    };
    let key = arg(1);
    let sid = arg(2);
    let mut ctx = json!({"kid":key,"sid":sid});
    let target = match parts.as_slice() {
        ["cmd_help"] => "help",
        ["cmd_show_id"] => "show_id",
        ["cmd_profile"] | ["cmd_show_profile"] => "custom_profile",
        ["cmd_referral"] => "referral",
        ["cmd_my_keys"] => "my_keys",
        ["cmd_trial"] | ["trial", _] => "trial",
        ["cmd_buy"] => "prepayment",
        ["cmd_balance_topup"] => {
            require(
                db::run(&app.db, |c| api::balance_enabled(c)).await?,
                "action_unavailable",
            )?;
            remember(app, chat, json!({"next":"topup_amount"})).await;
            "balance_topup_amount"
        }
        ["topup_amount"] => {
            let currency = db::run(&app.db, |c| setting(c, "base_currency")).await?;
            match payment::parse_amount(s(&message["text"]), &currency) {
                Some(value) => {
                    ctx["nominal"] = json!(value);
                    "payment_method_select_topup"
                }
                None => {
                    remember(app, chat, json!({"next":"topup_amount"})).await;
                    "balance_topup_amount_invalid"
                }
            }
        }
        ["topup", _] => {
            ctx = json!({"nominal":key});
            "payment_method_select_topup"
        }
        ["cmd_support"] => {
            remember(app, chat, json!({"next":"support"})).await;
            "support_start"
        }
        ["support_reply", _] => {
            let exists=db::run(&app.db,move|c|one(c,"SELECT id FROM support_threads WHERE id=? AND user_id=? AND user_telegram_id=? AND status='open' AND channel='telegram'",[key,uid,chat])).await?;
            if exists.is_null() {
                "support_thread_unavailable"
            } else {
                remember(app, chat, json!({"next":format!("support:{key}")})).await;
                "support_reply_start"
            }
        }
        ["support"] | ["support", _] => support::receive(app, uid, chat, key, message).await?,
        ["promo"] => {
            remember(app, chat, json!({"next":"applypromo"})).await;
            "promo_enter"
        }
        ["applypromo"] => {
            let code = s(&message["text"]).to_owned();
            let result = db::run(&app.db, move |c| api::promo(c, uid, "activate", &code)).await?;
            ctx["promo"] = result["promo"].clone();
            if result["ok"] == true {
                "promo_applied"
            } else {
                "promo_invalid"
            }
        }
        ["activate", _] => {
            let r = match keys::activate(app, uid, key, idem, "telegram".into()).await {
                Err(e) if matches!(e.downcast_ref::<Fault>(), Some(Fault("panel_unavailable"))) => {
                    return Ok(page(
                        s(&app.seed["access.unavailable"]),
                        vec![vec![home(app)]],
                    ));
                }
                r => r?,
            };
            if r["state"] == "retryable_failure" {
                return Ok(page(
                    s(&app.seed["access.pending"]),
                    vec![
                        vec![btn(
                            s(&app.seed["page.main.button.btn_my_keys"]),
                            &format!("key:{}", r["key_id"]),
                        )],
                        vec![home(app)],
                    ],
                ));
            }
            if !r["ok"].as_bool().unwrap_or(false) {
                "trial_already_used"
            } else {
                ctx["kid"] = r["key_id"].clone();
                if r["state"] == "ready" {
                    return delivery(app, uid, n(&r["key_id"])).await;
                }
                "key_details"
            }
        }
        ["key", _] => return key_card(app, uid, key).await,
        ["rename", _] => {
            remember(app, chat, json!({"next":format!("name:{key}")})).await;
            "key_rename_prompt"
        }
        ["name", _] => {
            keys::mutate(
                app,
                uid,
                key,
                "rename",
                json!({"name":message["text"]}),
                idem,
            )
            .await?;
            "my_keys"
        }
        ["delete", _] => {
            let item = keys::read(app, uid, key, "summary").await?;
            require(
                item["actions"]["key.delete"]["allowed"] == true,
                "action_unavailable",
            )?;
            let proof = format!("delete_ok:{key}:{}", token(10));
            remember(app, chat, json!({"confirm_delete":proof,"kid":key})).await;
            let label = s(&app.seed["page.key_details.button.btn_key_delete"]);
            let cancel = s(&app.seed["page.key_replace_confirm.button.btn_key_flow_back"]);
            return Ok(page(
                &format!("{label} <b>{}</b>?", html(s(&item["name"]))),
                vec![vec![btn(label, &proof), btn(cancel, &format!("key:{key}"))]],
            ));
        }
        ["devices", _] => {
            ctx["devices"] = keys::read(app, uid, key, "devices").await?["devices"].clone();
            "key_devices"
        }
        ["replace", _] => "key_replace_server_select",
        ["confirm", _, _] => "key_replace_confirm",
        ["configure", _] => "new_key_server_select",
        [action @ ("recreate" | "provision"), _, _] => {
            let replaced = *action == "recreate";
            let result = keys::mutate(
                app,
                uid,
                key,
                if replaced { "replace" } else { "configure" },
                json!({"server_id":sid}),
                idem,
            )
            .await;
            let info = |text: &str| {
                page(
                    text,
                    vec![vec![
                        btn(
                            s(&app.seed["page.main.button.btn_my_keys"]),
                            &format!("key:{key}"),
                        ),
                        home(app),
                    ]],
                )
            };
            if let Err(error) = result {
                let summary = db::run(&app.db, move |c| api::summary(c, uid, key)).await?;
                if summary["pending_operations"]
                    .as_array()
                    .is_some_and(|ops| !ops.is_empty())
                {
                    return Ok(info(s(&app.seed["access.pending"])));
                }
                return match error.downcast_ref::<Fault>() {
                    Some(Fault("server_full" | "server_unavailable")) if replaced => {
                        render(app, uid, "key_replace_server_unavailable", ctx).await
                    }
                    Some(Fault("panel_unavailable" | "panel_identity_changed")) => {
                        Ok(info(s(&app.seed["access.unavailable"])))
                    }
                    Some(Fault("action_unavailable")) if replaced => {
                        Ok(info(s(&app.seed["access.blocked"])))
                    }
                    _ => Err(error),
                };
            }
            return match delivery(app, uid, key).await {
                Ok(view) => Ok(view),
                Err(_) => Ok(info(s(&app.seed["access.pending"]))),
            };
        }
        ["renew", _] => "payment_tariff_select",
        ["tariff", _, _] => "payment_method_select",
        ["pay" | "surcharge", _, _, method] | ["fund", _, method] => {
            let (method, epoch) = method.split_at(method.find('~').unwrap_or(method.len()));
            let epoch = epoch.to_owned();
            let data = if parts[0] == "fund" {
                json!({"purpose":"balance_topup","nominal_amount_minor":key,"payment_type":method})
            } else {
                if method == "balance" {
                    let short =
                        db::run(&app.db, move |c| {
                            require(api::balance_enabled(c)?, "action_unavailable")?;
                            let amount = n(&one(
                                c,
                                "SELECT personal_balance FROM users WHERE id=?",
                                [uid],
                            )?["personal_balance"]);
                            let cost = n(&one(
                                c,
                                "SELECT price_minor FROM tariffs WHERE id=?",
                                [sid],
                            )?["price_minor"]);
                            Ok(amount < payment::discounted(cost, payment::discount(c, uid)?)?)
                        })
                        .await?;
                    if short {
                        ctx["partial"] = json!(true);
                        return render(app, uid, "payment_method_select", ctx).await;
                    }
                }
                json!({"purpose":if key==0{"key_purchase"}else{"key_renewal"},"key_id":(key>0).then_some(key),"tariff_id":sid,"payment_type":method,"use_balance":parts[0]=="surcharge"})
            };
            let order = db::run(&app.db, move |c| {
                let existing=one(c,"SELECT order_id FROM account_operations WHERE user_id=? AND kind='order.create' AND idempotency_key=?",params![uid,&idem])?;
                if let Some(id)=existing["order_id"].as_str(){return Ok(id.to_owned())}
                require(payment::currency_epoch(c)?==epoch,"action_unavailable")?;
                let q = payment::quote(c, uid, data, "telegram")?;
                payment::create(c, uid, s(&q["quote_id"]), "telegram", &idem)
            })
            .await?;
            return checkout(app, uid, chat, &order, "start").await;
        }
        ["order", id] => return checkout(app, uid, chat, id, "check").await,
        [what @ ("cancel" | "methods"), id] => {
            let v = payment::process(app, uid, id, "cancel").await?;
            if v["status"] == "paid" {
                return checkout(app, uid, chat, id, "read").await;
            }
            if *what == "methods" {
                if v["purpose"] == "balance_topup" {
                    require(
                        v["base_currency"]
                            == db::run(&app.db, |c| setting(c, "base_currency")).await?,
                        "action_unavailable",
                    )?;
                    ctx = json!({"nominal":v["nominal_amount_minor"]});
                    "payment_method_select_topup"
                } else {
                    ctx = json!({"kid":v["subscription_id"],"sid":v["tariff_id"]});
                    "payment_method_select"
                }
            } else {
                "payment_canceled"
            }
        }
        ["page", name] => name,
        _ => "main",
    };
    render(app, uid, target, ctx).await
}
pub async fn checkout(app: &App, uid: i64, chat: i64, id: &str, action: &str) -> Result<Value> {
    let v = payment::process(app, uid, id, action).await?;
    if v["status"] == "canceled" {
        return render(app, uid, "payment_canceled", json!({})).await;
    }
    if v["status"] == "paid" {
        let order = id.to_string();
        let coupon = db::run(&app.db, move |c| notices::coupon(c, uid, &order)).await?;
        let mut view = if v["purpose"] == "balance_topup" {
            render(
                app,
                uid,
                "balance_topup_result",
                json!({"payment":v,"coupon":coupon}),
            )
            .await?
        } else if v["access_status"] == "ready" {
            let mut view = delivery(app, uid, n(&v["subscription_id"])).await?;
            if !coupon.is_empty() {
                view["text"] = json!(format!("{}\n\n{coupon}", s(&view["text"])));
            }
            view
        } else if v["access_status"] == "unconfigured" {
            render(
                app,
                uid,
                "new_key_server_select",
                json!({"kid":v["subscription_id"],"coupon":coupon}),
            )
            .await?
        } else {
            render(app, uid, "my_keys", json!({})).await?
        };
        if action != "read" {
            view["_notice"] = json!(format!("order:{id}"));
        }
        return Ok(view);
    }
    if v["presentation"] == "unavailable" {
        return render(
            app,
            uid,
            "payment_unavailable",
            json!({"payment":v,"kid":v["subscription_id"]}),
        )
        .await;
    }
    if v["presentation"] == "placeholder" {
        return render(app, uid, "demo_payment", json!({"payment":v})).await;
    }
    if v["presentation"] == "telegram_invoice" {
        invoice::issue(app, uid, id, chat).await?;
        return Ok(Value::Null);
    }
    let view = match s(&v["purpose"]) {
        "balance_topup" => "payment_link_topup",
        "key_renewal" => "payment_link_renewal",
        _ => "qr_payment",
    };
    let mut result = render(
        app,
        uid,
        view,
        json!({"payment":v,"kid":v["subscription_id"]}),
    )
    .await?;
    if !s(&v["payment_url"]).is_empty() {
        result["qr"] = v["payment_url"].clone();
    }
    Ok(result)
}
pub async fn delivery(app: &App, uid: i64, kid: i64) -> Result<Value> {
    let access = keys::read(app, uid, kid, "access").await?;
    let mut v = render(app, uid, "key_delivery", json!({"kid":kid,"access":access})).await?;
    v["reply_markup"]["inline_keyboard"].as_array_mut().context("keyboard")?.insert(0,json!([{"text":app.seed["page.key_details.button.btn_key_show_subscription"],"url":access["url"],"style":"success"}]));
    Ok(v)
}
pub async fn render(app: &App, uid: i64, screen: &str, ctx: Value) -> Result<Value> {
    let screen = screen.to_owned();
    let runtime = app.clone();
    db::run(&app.db, move |c| {
        pages::render(c, &runtime, uid, &screen, &ctx)
    })
    .await
}

pub async fn key_card(app: &App, uid: i64, key: i64) -> Result<Value> {
    let mut ctx = json!({"kid":key});
    ctx["summary"] = keys::read(app, uid, key, "summary").await?;
    if ctx["summary"]["access_status"] == "ready" {
        ctx["access"] = keys::read(app, uid, key, "access")
            .await
            .unwrap_or_default();
    }
    let unavailable = ctx["summary"]["access_status"] == "ready"
        && ctx["access"]["url"].is_null()
        && matches!(
            s(&ctx["summary"]["state"]),
            "active" | "awaiting_first_use" | "state_unavailable"
        );
    let mut page = render(app, uid, "key_details", ctx).await?;
    if unavailable {
        page["text"] = json!(format!(
            "{}\n\n{}",
            s(&page["text"]),
            s(&app.seed["access.unavailable"])
        ));
    }
    Ok(page)
}
