//! Edition is pinned to each database; no global process switch or paid fallback.
use crate::*;
use serde::{Deserialize, Serialize};
use telegram::{btn, page};
#[derive(Serialize, Deserialize, Default, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum Edition {
    #[default]
    Commercial,
    Free,
}
impl config::Config {
    pub fn free(&self) -> bool {
        self.edition == Edition::Free
    }
}
pub fn free(c: &Connection) -> Result<bool> {
    Ok(setting(c, "wtpn_edition")? == "free")
}
fn num(c: &Connection, k: &str) -> Result<i64> {
    Ok(setting(c, k)?.parse().unwrap_or_default())
}
pub fn init(c: &mut Connection, cfg: &config::Config) -> Result<String> {
    let tx = c.transaction()?;
    let mode = if cfg.free() { "free" } else { "commercial" };
    let old = setting(&tx, "wtpn_edition")?;
    ensure!(old.is_empty() || old == mode, "database edition mismatch");
    if old.is_empty() {
        if cfg.free() {
            ensure!(one(&tx,"SELECT 1 FROM payments UNION ALL SELECT 1 FROM users UNION ALL SELECT 1 FROM vpn_keys LIMIT 1",[])?.is_null(),"FREE requires its own empty database");
            tx.execute("INSERT INTO tariffs(name,duration_days,traffic_limit_gb,max_ips,is_visible,group_id) VALUES('FREE WTPN',0,0,0,0,1)",[])?;
            set(&tx, "free_tariff", &tx.last_insert_rowid().to_string())?;
            for (k, v) in [
                ("free_enabled", "1"),
                ("free_auto", "0"),
                ("free_reset", "0"),
                ("free_interval", "0"),
                ("referral_enabled", "0"),
                ("key_name_prefix", "FREE WTPN"),
            ] {
                set(&tx, k, v)?;
            }
            tx.execute(
                "UPDATE pages SET text_default='🔑 <b>FREE WTPN</b>' WHERE page_key='main'",
                [],
            )?;
        }
        set(&tx, "wtpn_edition", mode)?;
    }
    if cfg.free() {
        let lang = setting(&tx, "installation_language")?;
        let seed = db::seed(&lang, false)?;
        // Leave the administrator's custom text and button titles intact.
        tx.execute(
            "UPDATE pages SET text_default=? WHERE page_key='help' AND text_default<>?1",
            [s(&seed["free.help"])],
        )?;
        let title = setting(&tx, "donate_title")?;
        if title.is_empty() || (lang != "ru" && title == "❤️ Поддержать проект")
        {
            set(&tx, "donate_title", s(&seed["free.donate"]))?;
        }
    }
    let mut ns = setting(&tx, "client_namespace")?;
    if ns.is_empty() {
        ns = uuid::Uuid::new_v4().simple().to_string()[..16].to_owned();
        set(&tx, "client_namespace", &ns)?;
    }
    tx.commit()?;
    Ok(if cfg.free() {
        format!("free_wtpn_{ns}_")
    } else {
        String::new()
    })
}
// Keep the old URL on Telegram. A web visitor must never be sent to a bot-only link.
const DONATE_TG: &str = "donate_url";
const DONATE_WEB: &str = "donate_web_url";

pub fn web_donation(c: &Connection) -> Result<Value> {
    donation(c, DONATE_WEB)
}

fn donation(c: &Connection, key: &str) -> Result<Value> {
    let url = setting(c, key)?;
    let enabled = free(c)? && setting(c, "donate_on")? == "1" && valid(&url);
    Ok(
        json!({"enabled":enabled,"url":if enabled{url}else{String::new()},"title":setting(c,"donate_title")?}),
    )
}
pub fn valid(v: &str) -> bool {
    v.len() <= 1024
        && !v.contains(char::is_whitespace)
        && url::Url::parse(v).is_ok_and(|u| {
            u.scheme() == "https"
                && u.has_host()
                && u.username().is_empty()
                && u.password().is_none()
        })
}
pub fn api_route(route: &str) -> bool {
    matches!(
        route.split('/').collect::<Vec<_>>().as_slice(),
        ["bootstrap" | "me" | "help" | "subscriptions"]
            | ["auth" | "account", ..]
            | ["ui", "settings"]
            | ["client-import", "resolve"]
            | ["key-operations", _]
            | ["subscriptions", _]
            | [
                "subscriptions",
                _,
                "access" | "devices" | "replace" | "rename" | "configure" | "delete"
            ]
            | ["subscriptions", _, "devices", _, "delete"]
    )
}
pub fn allowed(cmd: &str) -> bool {
    let mut parts = cmd.split(':');
    let a = parts.next().unwrap_or_default();
    let b = parts.next().unwrap_or_default();
    match a {
        "admin_k" => matches!(
            b,
            "show"
                | "card"
                | "remove"
                | "reset"
                | "confirm"
                | "extend"
                | "save_extend"
                | "devices"
                | "unlink"
                | "detach"
                | "restore"
        ),
        "admin_text" => !matches!(b, "prepayment"),
        "admin_sync" => matches!(
            b,
            "drop" | "remove" | "force" | "force_confirm" | "delete" | "confirm_delete" | "detach"
        ),
        "admin_field" | "admin_store" => matches!(
            b,
            "srvname" | "connection" | "capacity" | "panel" | "server" | "servername"
        ),
        "admin_cleanup" => matches!(b, "open" | "preview" | "journal"),
        "admin_flag" => b == "18",
        "admin_cfg" => {
            matches!(b, "" | "list" | "check" | "sync")
                || matches!(b, "open" | "set" | "save")
                    && matches!(
                        parts.next(),
                        Some(
                            "0" | "1"
                                | "4"
                                | "5"
                                | "6"
                                | "8"
                                | "9"
                                | "11"
                                | "12"
                                | "13"
                                | "19"
                                | "20"
                                | "21"
                        )
                    )
        }
        "admin_panel"
        | "admin_bot_settings"
        | "admin_servers"
        | "admin_server"
        | "admin_addserver"
        | "admin_addsrv"
        | "admin_toggle_server"
        | "admin_select"
        | "admin_inbounds"
        | "admin_save"
        | "admin_server_groups"
        | "admin_groupserver"
        | "admin_sub_format"
        | "admin_sub_check"
        | "admin_sub_servers"
        | "admin_users"
        | "admin_user"
        | "admin_find"
        | "admin_search"
        | "admin_filters"
        | "admin_adduser"
        | "admin_newuser"
        | "admin_ticket"
        | "admin_ban"
        | "admin_reply"
        | "admin_answer"
        | "admin_remove"
        | "admin_remove_ok"
        | "admin_backup"
        | "admin_edit_texts"
        | "admin_appearance"
        | "admin_marketing"
        | "admin_broadcast"
        | "admin_audience"
        | "admin_preview"
        | "admin_compose"
        | "admin_send"
        | "admin_mail_close"
        | "admin_mail_poll"
        | "admin_mail_stop"
        | "admin_mail_saved"
        | "admin_telegram"
        | "admin_web"
        | "admin_notifications"
        | "admin_free"
        | "admin_donate"
        | "admin_team"
        | "support"
        | "support_reply"
        | "link"
        | "cmd_my_keys"
        | "cmd_back_main"
        | "cmd_help"
        | "cmd_show_id"
        | "cmd_support"
        | "free"
        | "key"
        | "replace"
        | "confirm"
        | "recreate"
        | "rename"
        | "delete"
        | "delete_ok"
        | "name"
        | "devices"
        | "device"
        | "unlink"
        | "configure"
        | "provision"
        | "input" => true,
        _ => false,
    }
}
pub fn filter(v: &mut Value) {
    if let Some(rows) = v["reply_markup"]["inline_keyboard"].as_array_mut() {
        for row in rows.iter_mut() {
            if let Some(items) = row.as_array_mut() {
                items.retain(|b| b["callback_data"].as_str().is_none_or(allowed));
            }
        }
        rows.retain(|r| r.as_array().is_some_and(|x| !x.is_empty()));
    }
}
pub fn claim_identity(c: &Connection, id: i64, kind: &str, value: &str) -> Result<()> {
    if value.is_empty() || !free(c)? {
        return Ok(());
    }
    let hash = digest(format!("{kind}:{value}"));
    let owner = one(c, "SELECT owner FROM free_claims WHERE identity=?", [&hash])?;
    require(
        owner.is_null() || owner["owner"] == id,
        "subscription_owned",
    )?;
    if !one(c, "SELECT 1 FROM vpn_keys WHERE user_id=?", [id])?.is_null() {
        c.execute(
            "INSERT OR IGNORE INTO free_claims VALUES(?,?)",
            params![hash, id],
        )?;
    }
    Ok(())
}
fn reserve(c: &mut Connection, id: i64) -> Result<i64> {
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    require(free(&tx)?, "action_unavailable")?;
    let u = one(
        &tx,
        "SELECT u.telegram_id,e.login FROM users u LEFT JOIN account_credentials e ON e.user_id=u.id WHERE u.id=? AND is_banned=0 AND deletion_pending=0 AND merged_into_user_id IS NULL",
        [id],
    )?;
    require(
        !u.is_null() && (u["telegram_id"].is_i64() || u["login"].is_string()),
        "access_denied",
    )?;
    let existing = one(&tx, "SELECT id FROM vpn_keys WHERE user_id=?", [id])?;
    if let Some(kid) = existing["id"].as_i64() {
        return Ok(kid);
    }
    require(num(&tx, "maintenance")? == 0, "service_unavailable")?;
    require(
        num(&tx, &format!("free_revoked_{id}"))? == 0,
        "issue_disabled",
    )?;
    require(num(&tx, "free_enabled")? == 1, "issue_disabled")?;
    require(!api::servers(&tx, 1)?.is_empty(), "server_unavailable")?;
    let tariff = one(
        &tx,
        "SELECT * FROM tariffs WHERE id=?",
        [num(&tx, "free_tariff")?],
    )?;
    let kid = keys::issue(&tx, id, &tariff)?;
    if let Some(tg) = u["telegram_id"].as_i64() {
        claim_identity(&tx, id, "tg", &tg.to_string())?;
    }
    let days = num(&tx, "free_reset")?;
    tx.execute("INSERT INTO free_keys(key_id,reset_at) VALUES(?,CASE WHEN ?>0 THEN unixepoch()+?*86400 END)",[kid,days,days])?;
    tx.commit()?;
    Ok(kid)
}
pub async fn get(app: &App, id: i64) -> Result<Value> {
    require(app.cfg.free(), "route_not_found")?;
    let kid=db::run(&app.db,move|c|{
 let used:i64=c.query_row("INSERT INTO auth_rate_limits VALUES(?,unixepoch(),1) ON CONFLICT(bucket) DO UPDATE SET count=CASE WHEN window_start+60<=unixepoch() THEN 1 ELSE count+1 END,window_start=CASE WHEN window_start+60<=unixepoch() THEN unixepoch() ELSE window_start END RETURNING count",[format!("free:{id}")],|r|r.get(0))?;
 require(used<=20,"rate_limited")?;
 reserve(c,id)
 }).await?;
    let k = keys::read(app, id, kid, "summary").await?;
    if k["access_status"] != "ready"
        && k["actions"]["key.configure.start"]["allowed"] != true
        && k["pending_operations"]
            .as_array()
            .is_none_or(|a| a.is_empty())
    {
        return Ok(k);
    }
    if k["access_status"] != "ready" {
        let epoch=db::run(&app.db,move|c|Ok(n(&one(c,"SELECT count(*) epoch FROM account_operations WHERE kind='key.configure' AND user_id=? AND result_json IS NOT NULL AND json_extract(request_json,'$.inputs.key_id')=?", [id,kid])?["epoch"]))).await?;
        let servers = k["servers"].as_array().context("missing servers")?;
        let mut ok = false;
        for srv in servers {
            let sid = n(&srv["id"]);
            let r = keys::mutate(
                app,
                id,
                kid,
                "configure",
                json!({"server_id":sid}),
                format!("free-{kid}-{sid}-{epoch}"),
            )
            .await;
            match r {
                Ok(_) => {
                    ok = true;
                    break;
                }
                Err(e)
                    if e.downcast_ref::<Fault>()
                        .is_some_and(|f| f.0 == "server_full") =>
                {
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
        require(ok, "server_unavailable")?;
    }
    keys::read(app, id, kid, "summary").await
}
pub fn can_replace(c: &Connection, kid: i64) -> Result<bool> {
    Ok(one(
        c,
        "SELECT 1 FROM free_keys WHERE key_id=? AND replaced+?>unixepoch()",
        [kid, num(c, "free_interval")? * 60],
    )?
    .is_null())
}
pub fn schedule(c: &Connection) -> Result<()> {
    let days = num(c, "free_reset")?;
    let auto = num(c, "free_auto")? == 1;
    let due = rows(
        c,
        "SELECT k.id,t.duration_days,coalesce(k.expires_at<=CURRENT_TIMESTAMP,0) expired,coalesce(f.reset_at<=unixepoch(),0) reset FROM free_keys f JOIN vpn_keys k ON k.id=f.key_id JOIN tariffs t ON k.tariff_id=t.id JOIN users u ON u.id=k.user_id WHERE u.is_banned=0 AND u.deletion_pending=0 AND NOT EXISTS(SELECT 1 FROM rust_key_sync r WHERE r.key_id=k.id AND reset_stage!='') AND NOT EXISTS(SELECT 1 FROM account_operations a WHERE a.user_id=u.id AND result_json IS NULL) AND ((? AND k.expires_at<=CURRENT_TIMESTAMP) OR (? AND f.reset_at<=unixepoch()))",
        [auto, days > 0],
    )?;
    for row in due {
        let kid = n(&row["id"]);
        let reset = days > 0 && row["reset"] == 1;
        if auto && row["expired"] == 1 {
            c.execute("UPDATE vpn_keys SET expires_at=CASE WHEN ?=0 THEN NULL ELSE datetime('now','+'||?||' days') END WHERE id=?",[n(&row["duration_days"]),n(&row["duration_days"]),kid])?;
            c.execute("UPDATE users SET last_subscription_at=unixepoch() WHERE id=(SELECT user_id FROM vpn_keys WHERE id=?)",[kid])?;
        }
        if reset {
            c.execute(
                "UPDATE free_keys SET reset_at=unixepoch()+?*86400 WHERE key_id=?",
                [days, kid],
            )?;
            c.execute("DELETE FROM rust_traffic_offsets WHERE key_id=?", [kid])?;
            c.execute("UPDATE vpn_keys SET traffic_used=0,traffic_notified_pct=100,traffic_updated_at=NULL WHERE id=?",[kid])?;
        }
        c.execute("INSERT INTO rust_key_sync(key_id,reset_stage) VALUES(?,?) ON CONFLICT(key_id) DO UPDATE SET reset_stage=excluded.reset_stage,next_try=0",params![kid,if reset{"admin-reset"}else{"admin-push"}])?;
    }
    Ok(())
}

pub fn main_menu(app: &App, c: &Connection, uid: i64) -> Result<Vec<Vec<Value>>> {
    let mut kb = vec![];
    let owned = !one(c, "SELECT id FROM vpn_keys WHERE user_id=?", [uid])?.is_null();
    if !owned {
        kb.push(vec![btn(s(&app.seed["free.get"]), "free")]);
        kb.last_mut().unwrap()[0]["style"] = json!("success");
    }
    kb.push(vec![
        btn(s(&app.seed["free.mine"]), "cmd_my_keys"),
        btn(s(&app.seed["page.main.button.btn_help"]), "cmd_help"),
    ]);
    kb.last_mut().unwrap()[0]["style"] = json!("primary");
    let d = donation(c, DONATE_TG)?;
    if d["enabled"] == true {
        kb.push(vec![json!({"text":d["title"],"url":d["url"]})]);
    }
    if app.ui.is_some() {
        kb.push(vec![
            json!({"text":app.seed["page.main.button.open_web_cabinet"],"url":app.origin}),
        ]);
    }
    Ok(kb)
}
pub fn dashboard(c: &Connection) -> Result<Value> {
    let x = one(
        c,
        "SELECT (SELECT count(*) FROM servers WHERE is_active=1) servers,(SELECT count(*) FROM users WHERE merged_into_user_id IS NULL) users,(SELECT count(*) FROM users WHERE is_banned=1) banned,count(*) total,coalesce(sum(traffic_used),0) used,count(*) FILTER (WHERE server_id IS NOT NULL AND (expires_at IS NULL OR expires_at>CURRENT_TIMESTAMP) AND (traffic_limit=0 OR traffic_used<traffic_limit) AND user_id IN (SELECT id FROM users WHERE is_banned=0)) active FROM vpn_keys",
        [],
    )?;
    Ok(page(
        &format!(
            "⚙️ <b>FREE WTPN</b>\n🖥 Активных серверов — {}\n👥 Пользователей — {}\n🔑 Подписок — {}\n🟢 Активных — {}\n🔴 Заблокировано — {}\n📊 Использовано — {:.2} ГБ",
            x["servers"],
            x["users"],
            x["total"],
            x["active"],
            x["banned"],
            n(&x["used"]) as f64 / 1073741824.
        ),
        vec![
            vec![
                btn("🖥 Серверы", "admin_servers"),
                btn("👥 Пользователи", "admin_users"),
            ],
            vec![btn("⚙️ Настройки бесплатной подписки", "admin_free")],
            vec![
                btn("📢 Telegram", "admin_broadcast"),
                btn("⚙️ Настройки", "admin_bot_settings"),
            ],
            vec![
                btn("👤 Администраторы", "admin_team"),
                btn("🏠 На главную", "cmd_back_main"),
            ],
        ],
    ))
}
fn donation_menu(c: &Connection, op: &str, field: &str, value: &str) -> Result<Value> {
    let mut links = [
        (DONATE_TG, "Telegram", setting(c, DONATE_TG)?),
        (DONATE_WEB, "Сайт", setting(c, DONATE_WEB)?),
    ];
    let mut enabled = setting(c, "donate_on")? == "1";
    match op {
        "save" if field == "donate_title" => {
            require(
                !value.is_empty()
                    && value.chars().count() <= 55
                    && !value.contains(char::is_control),
                "invalid_request",
            )?;
            set(c, field, value)?;
        }
        "save" | "clear" => {
            // The old single-link delete button had no field.
            let key = if op == "clear" && field.is_empty() {
                DONATE_TG
            } else {
                field
            };
            let first_link = !links.iter().any(|(_, _, url)| valid(url));
            let (_, _, url) = links
                .iter_mut()
                .find(|(k, _, _)| *k == key)
                .ok_or(Fault("invalid_request"))?;
            if op == "save" {
                require(
                    valid(value) && !value.contains(char::is_control),
                    "invalid_request",
                )?;
                *url = value.to_owned();
                enabled |= first_link;
            } else {
                url.clear();
            }
            set(c, key, url)?;
        }
        "toggle" => enabled = !enabled,
        _ => {}
    }
    let configured = links.iter().any(|(_, _, url)| valid(url));
    enabled &= configured;
    if matches!(op, "save" | "clear" | "toggle") {
        set(c, "donate_on", if enabled { "1" } else { "0" })?;
    }
    let status = if enabled {
        "🟢 Включено"
    } else {
        "⚪ Отключено"
    };
    let mut text = format!(
        "❤️ <b>Поддержка проекта</b>\n{status}\nКнопка «{}»\n",
        html(&setting(c, "donate_title")?)
    );
    let mut kb = vec![];
    for (key, channel, url) in links {
        let address = if valid(&url) {
            format!("<code>{}</code>", html(&url))
        } else {
            "не задана".to_owned()
        };
        text.push_str(&format!("\n<b>{channel}</b> · {address}"));
        kb.push(vec![btn(
            &format!("✏️ Ссылка · {channel}"),
            &format!("admin_donate:edit:{key}"),
        )]);
        if valid(&url) {
            kb.push(vec![
                json!({"text":format!("↗️ {channel}"),"url":url}),
                btn("🗑 Удалить", &format!("admin_donate:clear:{key}")),
            ]);
        }
    }
    kb.push(vec![btn(
        "✏️ Название кнопки",
        "admin_donate:edit:donate_title",
    )]);
    if configured {
        kb.push(vec![btn(
            if enabled {
                "Отключить"
            } else {
                "Включить"
            },
            "admin_donate:toggle",
        )]);
    }
    kb.push(vec![btn("⬅️ Назад", "admin_bot_settings")]);
    Ok(page(&text, kb))
}

pub async fn admin(app: &App, chat: i64, cmd: &str, msg: &Value, prev: &Value) -> Result<Value> {
    let mut args = cmd.split(':');
    let area = args.next().unwrap_or_default().to_owned();
    let op = args.next().unwrap_or_default().to_owned();
    let mut field = args.next().unwrap_or_default().to_owned();
    let value = s(&msg["text"]).trim().to_owned();
    if cmd == "admin_team:prompt" {
        telegram::remember(app, chat, json!({"next":"admin_team:add"})).await;
        return Ok(page(
            "Введите Telegram ID",
            vec![vec![btn("Назад", "admin_team")]],
        ));
    }
    if op == "add" {
        require(prev["next"] == cmd, "access_denied")?;
        field = value.clone();
    }
    let fields = if area == "admin_donate" {
        vec![
            (DONATE_TG, "HTTPS-ссылка для Telegram"),
            (DONATE_WEB, "HTTPS-ссылка для сайта"),
            ("donate_title", "Название кнопки"),
        ]
    } else {
        vec![
            ("name", "Название тарифа"),
            ("traffic_limit_gb", "Трафик, ГБ"),
            ("max_ips", "Устройства"),
            ("duration_days", "Срок, дней"),
            ("free_reset", "Сброс трафика, дней"),
            ("free_interval", "Пауза замены, минут"),
        ]
    };
    if op == "edit" {
        let label = fields
            .iter()
            .find(|x| x.0 == field)
            .ok_or(Fault("invalid_request"))?
            .1;
        telegram::remember(app, chat, json!({"next":format!("{area}:save:{field}")})).await;
        return Ok(page(
            &format!("Отправьте новое значение · {label}"),
            vec![vec![btn("⬅️ Назад", &area)]],
        ));
    }
    if op == "save" {
        require(
            prev["next"] == cmd && fields.iter().any(|x| x.0 == field),
            "access_denied",
        )?;
    }
    if area == "admin_donate" {
        return db::run(&app.db, move |c| {
            let tx = c.transaction()?;
            let result = donation_menu(&tx, &op, &field, &value)?;
            tx.commit()?;
            Ok(result)
        })
        .await;
    }
    let admins = app.cfg.admin_ids.clone();
    db::run(&app.db,move|c|{
 let tx=c.transaction()?;
 let mut kb=vec![];
 let mut title=String::new();
 let tid=num(&tx,"free_tariff")?;
 if area=="admin_team"{
 require(admins.contains(&chat),"access_denied")?;
 title=format!("Администраторы установки — {admins:?}");
 if matches!(op.as_str(),"add"|"remove"){
 let id=field.parse::<i64>()?;
 require(id>0&&!admins.contains(&id),"invalid_request")?;
 set(&tx,&format!("extra_admin_{id}"),if op=="add"{"1"}else{"0"})?;
 }
 for a in rows(&tx,"SELECT substr(key,13) id FROM settings WHERE key GLOB 'extra_admin_*' AND value='1'",[])?{
 let id=s(&a["id"]); kb.push(vec![btn(&format!("Снять права · {id}"),&format!("admin_team:remove:{id}"))]);}
 kb.push(vec![btn("➕ Добавить по ID","admin_team:prompt")]);
 }else {
 if op=="save"{
 require(!value.is_empty()&&!value.contains(char::is_control),"invalid_request")?;
 match field.as_str(){
 "name"=>{require(value.chars().count()<=55,"invalid_request")?;tx.execute("UPDATE tariffs SET name=? WHERE id=?",params![value,tid])?;},
 _=>{let v=value.parse::<i64>().map_err(|_|Fault("invalid_request"))?;
 require((0..=match field.as_str(){"traffic_limit_gb"=>10000000,"max_ips"=>999,"free_interval"=>5256000,_=>36500}).contains(&v),"invalid_request")?;
 if field.starts_with("free_"){set(&tx,&field,&v.to_string())?;
 if field=="free_reset"{tx.execute("UPDATE free_keys SET reset_at=CASE WHEN ?>0 THEN unixepoch()+?*86400 END",[v,v])?;}}
 else{tx.execute(&format!("UPDATE tariffs SET {field}=? WHERE id=?"),[v,tid])?;
 if field=="duration_days"{tx.execute("UPDATE tariffs SET duration_value=?,duration_unit='day' WHERE id=?",[v,tid])?;}}
 }
 }
 }
 if op=="toggle"&&matches!(field.as_str(),"free_enabled"|"free_auto"|"maintenance"){set(&tx,&field,if num(&tx,&field)?==1{"0"}else{"1"})?;}
 title.push_str("⚙️ Бесплатная подписка\nНоль снимает лимит или отключает таймер. Срок и трафик применяются к новым подпискам.\nСерверы и инбаунды настраиваются в группе №1.");
 for (k,name) in [("free_enabled","Выдача"),("free_auto","Автопродление"),("maintenance","Техработы")]{
 kb.push(vec![btn(&format!("{} {name}",if num(&tx,k)?==1{"🟢"}else{"⚪"}),&format!("admin_free:toggle:{k}"))]);}
 kb.push(vec![btn("📱 Режим устройств","admin_cfg:open:0")]);
 for (k,label) in fields{let v=if k.starts_with("free_"){setting(&tx,k)?}else{let t=one(&tx,"SELECT * FROM tariffs WHERE id=?",[tid])?;t[k].as_str().map(str::to_owned).unwrap_or_else(||t[k].to_string())};
 kb.push(vec![btn(&format!("✏️ {label}  {v}"),&format!("{area}:edit:{k}"))]);}
 }
 kb.push(vec![btn("⬅️ Назад","admin_panel")]);
 tx.commit()?;Ok(page(&title,kb))
 }).await
}

pub fn team(c: &Connection) -> Result<Vec<i64>> {
    Ok(rows(c,"SELECT CAST(substr(key,13) AS INTEGER) id FROM settings WHERE key GLOB 'extra_admin_*' AND value='1'",[])?.iter().map(|x|n(&x["id"])).collect())
}
impl Runtime {
    pub fn admins(&self) -> Vec<i64> {
        let mut ids = self.cfg.admin_ids.clone();
        if let Ok(v) = self.extra.read() {
            ids.extend(v.iter());
        }
        ids
    }
}
#[test]
fn free_timer_respects_separate_quotas_and_instance_boundary() -> Result<()> {
    let mut c = db::open(Path::new(":memory:"), "ru")?;
    let mut cfg: config::Config =
        serde_json::from_str(include_str!("../rust-config.example.json"))?;
    cfg.edition = Edition::Free;
    let prefix = init(&mut c, &cfg)?;
    assert_eq!(prefix, init(&mut c, &cfg)?);
    cfg.edition = Edition::Commercial;
    assert!(init(&mut c, &cfg).is_err());
    let uid = db::user(&c, &json!({"id":29}), "")?;
    let tid = num(&c, "free_tariff")?;
    c.execute("UPDATE tariffs SET duration_days=3 WHERE id=?", [tid])?;
    c.execute("INSERT INTO vpn_keys(user_id,tariff_id,traffic_used,expires_at) VALUES(?,?,101,datetime('now','-1 hour'))",[uid,tid])?;
    let kid = c.last_insert_rowid();
    c.execute(
        "INSERT INTO free_keys VALUES(?,unixepoch()-1,unixepoch())",
        [kid],
    )?;
    claim_identity(&c, uid, "tg", "29")?;
    assert!(claim_identity(&c, uid + 1, "tg", "29").is_err());
    set(&c, "free_interval", "1")?;
    assert!(!can_replace(&c, kid)?);
    set(&c, "free_auto", "1")?;
    schedule(&c)?;
    assert!(
        !one(
            &c,
            "SELECT id FROM vpn_keys WHERE expires_at>CURRENT_TIMESTAMP AND traffic_used=101",
            []
        )?
        .is_null()
    );
    c.execute("DELETE FROM rust_key_sync", [])?;
    set(&c, "free_reset", "7")?;
    schedule(&c)?;
    assert!(!one(&c, "SELECT id FROM vpn_keys WHERE traffic_used=0", [])?.is_null());
    assert_eq!(
        one(
            &c,
            "SELECT reset_stage FROM rust_key_sync WHERE key_id=?",
            [kid]
        )?["reset_stage"],
        "admin-reset"
    );
    Ok(())
}
