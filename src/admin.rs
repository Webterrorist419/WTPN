mod currency;
mod form;
mod server_add;
mod texts;
use crate::*;
use std::collections::BTreeSet;
use telegram::{btn, home, page, remember, translate};

fn menu(app: &App, label: &str, mut items: Vec<Vec<Value>>, back: &str) -> Value {
    let mut row = vec![home(app)];
    if !back.is_empty() {
        row.insert(0, btn("⬅️ Назад", back));
    }
    items.push(row);
    page(label, items)
}
fn line(label: &str, data: &str) -> Vec<Value> {
    vec![btn(label, data)]
}
// Only paginate the item rows. Commands such as "Add" and "Back" stay on every page.
fn paginate(rows: &mut Vec<Vec<Value>>, route: &str, requested: i64) {
    const SIZE: usize = 8;
    let pages = rows.len().div_ceil(SIZE);
    if pages <= 1 {
        return;
    }
    let page = (requested.max(0) as usize).min(pages - 1);
    rows.drain(..page * SIZE);
    rows.truncate(SIZE);
    let mut nav = vec![];
    if page > 0 {
        nav.push(btn("◀️ Ранее", &format!("{route}:{}", page - 1)));
    }
    if page + 1 < pages {
        nav.push(btn("Далее ▶️", &format!("{route}:{}", page + 1)));
    }
    rows.push(nav);
}
fn name(row: &Value) -> String {
    row["name"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| format!("#{}", row["id"]))
}
async fn inbounds(app: &App, chat: i64, cmd: &[&str], previous: &Value) -> Result<Value> {
    let id = cmd
        .get(1)
        .and_then(|v| v.parse().ok())
        .ok_or(Fault("invalid_request"))?;
    let srv = panel::server(app, id).await?;
    let endpoint = digest(
        json!([
            srv["host"],
            srv["port"],
            srv["web_base_path"],
            srv["protocol"],
            srv["selected_inbound_ids"],
            srv["inbound_group_id"]
        ])
        .to_string(),
    );
    let panel = panel::Panel::connect(app, srv.clone()).await?;
    let raw = panel.inbounds().await?;
    let available: Vec<_> = raw.iter().filter(|x| panel::regular(x)).collect();
    let mut selected = BTreeSet::<i64>::new();
    if cmd[0] == "admin_inbounds" {
        for x in &available {
            if panel::selected(&srv, x)? {
                selected.insert(n(&x["id"]));
            }
        }
    } else {
        require(
            previous["server"] == id && previous["endpoint"] == endpoint,
            "conflict",
        )?;
        selected = serde_json::from_value(previous["selected"].clone())?;
    }
    let ids: BTreeSet<_> = available.iter().map(|x| n(&x["id"])).collect();
    if cmd[0] == "admin_select" {
        let item = cmd
            .get(2)
            .and_then(|v| v.parse().ok())
            .ok_or(Fault("invalid_request"))?;
        require(ids.contains(&item), "invalid_request")?;
        if !selected.remove(&item) {
            selected.insert(item);
        }
    }
    if cmd[0] == "admin_save" {
        require(selected.is_subset(&ids), "conflict")?;
        let original = srv.clone();
        let data = json!(selected).to_string();
        let keys = db::run(&app.db, move |c| {
            let tx = c.transaction()?;
            require(
                one(&tx, "SELECT * FROM servers WHERE id=?", [id])? == original,
                "conflict",
            )?;
            tx.execute(
                "UPDATE servers SET selected_inbound_ids=?,inbound_group_id=NULL WHERE id=?",
                params![data, id],
            )?;
            let keys = rows(
                &tx,
                "SELECT id,panel_email,sub_id FROM vpn_keys WHERE server_id=?",
                [id],
            )?;
            tx.commit()?;
            Ok(keys)
        })
        .await?;
        // Saving the first inbound selection must not rewrite clients just imported from 3x-ui.
        if srv["selected_inbound_ids"] == "[]" && !keys.is_empty() {
            return Ok(menu(
                app,
                "✅ Инбаунды для новых подписок сохранены. Подключения существующих клиентов в 3x-ui остались без изменений.",
                vec![],
                &format!("admin_server:{id}"),
            ));
        }
        let modified = panel::Panel::connect(app, panel::server(app, id).await?).await?;
        let mut applied = 0;
        for key in &keys {
            if modified
                .sync(s(&key["panel_email"]), s(&key["sub_id"]))
                .await
                .is_ok()
            {
                applied += 1;
            }
        }
        let status = if applied == keys.len() {
            "✅"
        } else {
            "⚠️"
        };
        return Ok(menu(
            app,
            &format!(
                "{status} {} · {applied}/{}",
                html(s(&srv["name"])),
                keys.len()
            ),
            vec![],
            &format!("admin_server:{id}"),
        ));
    }
    remember(
        app,
        chat,
        json!({"server":id,"endpoint":endpoint,"selected":selected}),
    )
    .await;
    let mut list = vec![];
    for x in available {
        let item = n(&x["id"]);
        let status = if selected.contains(&item) {
            "☑️"
        } else {
            "⬜"
        };
        list.push(line(
            &format!(
                "{status} #{item} · {} · {} · {}",
                s(&x["remark"]),
                s(&x["protocol"]),
                n(&x["port"])
            ),
            &format!("admin_select:{id}:{item}"),
        ));
    }
    list.push(line(
        &translate(app, "admin_servers.add_server_confirm_kb.1"),
        &format!("admin_save:{id}"),
    ));
    Ok(menu(
        app,
        &format!("{} · Inbound", html(s(&srv["name"]))),
        list,
        &format!("admin_server:{id}"),
    ))
}
pub(super) const FLAGS: &[&str] = &[
    "referral_enabled",
    "web_telegram_login_enabled",
    "web_recovery_email_enabled",
    "coupon_auto_enabled",
    "coupon_lapsed_enabled",
    "stars_enabled",
    "cards_enabled",
    "cryptobot_enabled",
    "yookassa_qr_enabled",
    "stripe_enabled",
    "wata_enabled",
    "platega_enabled",
    "cardlink_enabled",
    "paypal_enabled",
    "nowpayments_enabled",
    "paytabs_enabled",
    "myfatoorah_enabled",
    "demo_payment_enabled",
    "expired_key_deletion_notifications_enabled",
];
pub async fn handle(
    app: &App,
    chat: i64,
    command: &str,
    message: &Value,
    previous: Value,
) -> Result<Value> {
    require(app.admins().contains(&chat), "access_denied")?;
    require(
        !app.cfg.free() || edition::allowed(command),
        "access_denied",
    )?;
    let area = command.split(':').next().unwrap_or_default();
    if area == "admin_email" {
        return mail::admin(app, chat, command, message, &previous).await;
    }
    if app.cfg.free() && area == "admin_panel" {
        return db::run(&app.db, |c| edition::dashboard(c)).await;
    }
    if app.cfg.free() && matches!(area, "admin_free" | "admin_donate" | "admin_team") {
        let out = edition::admin(app, chat, command, message, &previous).await?;
        if area == "admin_team" {
            let ids = db::run(&app.db, |c| edition::team(c)).await?;
            *app.extra.write().map_err(|_| Fault("internal_error"))? = ids;
        }
        return Ok(out);
    }
    if matches!(
        command.split(':').next(),
        Some(
            "admin_rates"
                | "admin_payment_rates"
                | "admin_payment_rate_edit"
                | "admin_base_currency_select"
                | "admin_currency_input"
                | "admin_base_currency_confirm"
                | "admin_currency"
        )
    ) {
        return currency::handle(app, chat, command, message, previous).await;
    }
    if matches!(command, "admin_edit_texts" | "admin_appearance")
        || command.starts_with("admin_text:")
    {
        return texts::handle(app, chat, command, message, previous).await;
    }
    form::handle(app, chat, command, message, previous).await
}
async fn dispatch(
    app: &App,
    chat: i64,
    command: &str,
    message: &Value,
    previous: Value,
) -> Result<Value> {
    let command = if matches!(command, "admin_cfg:list" | "admin_cfg") {
        "admin_bot_settings"
    } else {
        command
    };
    let args: Vec<_> = command.split(':').collect();
    let action = args[0];
    let arg = args.get(1).copied().unwrap_or("");
    let id = arg.parse::<i64>().unwrap_or_default();
    let text = s(&message["text"]).trim();
    let back = "admin_panel";
    if matches!(action, "admin_ticket" | "admin_reply" | "admin_answer") {
        return support::admin(app, chat, &args, message, &previous).await;
    }
    if action.starts_with("admin_promo_")
        || matches!(
            action,
            "admin_codes"
                | "admin_addpromo"
                | "admin_newpromo"
                | "admin_coupon_batch"
                | "admin_coupon_generate"
        )
    {
        return promotions::handle(app, chat, command, text, &previous).await;
    }
    if action == "admin_cleanup" {
        return removal::overview(app, arg).await;
    }
    if matches!(action, "admin_confirmdel" | "admin_deletetariff") {
        return catalog_admin::delete_tariff(app, chat, id, &args, &previous).await;
    }
    if action == "admin_sync" {
        return panel_sync::handle(app, chat, &args, &previous).await;
    }
    if action == "admin_reset" {
        return customize::handle(app, chat, &args, message, &previous).await;
    }
    if action == "admin_modules" {
        return module_jobs::dashboard(app, &args).await;
    }
    if action == "admin_cfg" {
        let result = controls::handle(app, chat, &args, message, &previous).await;
        if result.is_err()
            && let ["admin_cfg", "check" | "sync", sid] = args.as_slice()
        {
            let sid = sid.parse::<i64>()?;
            return Ok(menu(
                app,
                "Не удалось связаться с 3x-ui. Проверьте адрес панели, доступность сервера и данные входа.",
                vec![line(
                    "⚙️ Изменить подключение",
                    &format!("admin_field:connection:{sid}"),
                )],
                &format!("admin_server:{sid}"),
            ));
        }
        return result;
    }
    if action == "admin_k" {
        return admin_keys::handle(app, chat, &args, message, &previous).await;
    }
    if matches!(args.as_slice(), ["admin_field", "connection", _]) {
        return server_add::handle(app, chat, &args, message, previous).await;
    }
    if matches!(action, "admin_field" | "admin_store") {
        return catalog_admin::edit(app, chat, &args, message, &previous).await;
    }
    if action.starts_with("admin_provider")
        || action.starts_with("admin_refs")
        || matches!(action, "admin_rate_edit" | "admin_rate_save")
    {
        return finance::handle(app, chat, &args, message, &previous).await;
    }
    if matches!(
        action,
        "admin_broadcast"
            | "admin_audience"
            | "admin_compose"
            | "admin_preview"
            | "admin_send"
            | "admin_mail_saved"
            | "admin_mail_stop"
            | "admin_mail_poll"
            | "admin_mail_close"
    ) {
        return audience::handle(app, chat, &args, message, &previous).await;
    }
    if action == "admin_backup" {
        let message = match backup::send(app, Some(chat)).await {
            Ok(0) => "✅ Резервная копия отправлена.",
            Ok(_) => "⚠️ Резервная копия отправлена. Некоторым панелям не удалось передать базу.",
            Err(_) => {
                "Не удалось создать или отправить архив. Проверьте свободное место, размер файла и связь с Telegram."
            }
        };
        return Ok(menu(app, message, vec![], "admin_bot_settings"));
    }
    if matches!(action, "admin_remove" | "admin_remove_ok") {
        let confirm = if action == "admin_remove_ok" {
            Some(*args.get(2).ok_or(Fault("invalid_request"))?)
        } else {
            None
        };
        return removal::dialog(app, chat, id, confirm, &previous).await;
    }
    if matches!(action, "admin_inbounds" | "admin_select" | "admin_save") {
        return match inbounds(app, chat, &args, &previous).await {
            Ok(view) => Ok(view),
            Err(error) => {
                let reason = match error.downcast_ref::<Fault>() {
                    Some(Fault("conflict")) => {
                        "Список инбаундов изменился или время выбора истекло. Откройте список заново."
                    }
                    _ => {
                        "Не удалось обновить инбаунды. Проверьте подключение к 3x-ui и права доступа к панели."
                    }
                };
                Ok(menu(
                    app,
                    reason,
                    vec![line("🔄 Открыть список", &format!("admin_inbounds:{id}"))],
                    &format!("admin_server:{id}"),
                ))
            }
        };
    }
    if matches!(action, "admin_addserver" | "admin_addsrv") {
        return match server_add::handle(app, chat, &args, message, previous).await {
            Err(error)
                if matches!(
                    error.downcast_ref::<Fault>(),
                    Some(Fault("action_unavailable" | "conflict"))
                ) =>
            {
                Ok(menu(
                    app,
                    "Форма устарела. Заново откройте нужный сервер или добавьте новый.",
                    vec![],
                    "admin_servers",
                ))
            }
            result => result,
        };
    }
    let prompt: Option<(String, String)> = match action {
        "admin_addgroup" => Some(("admin_newgroup".into(), "📂 Название группы".into())),
        "admin_adduser" => Some(("admin_newuser".into(), "Telegram ID".into())),
        "admin_find" => Some((
            "admin_search".into(),
            "Telegram ID / @username / #ID".into(),
        )),
        "admin_credit" => Some((format!("admin_amount:{id}"), "± 100.00".into())),
        "admin_editname" => Some((format!("admin_tariffname:{id}"), "✏️ Название".into())),
        "admin_editprice" => Some((format!("admin_tariffprice:{id}"), "💳 100.00".into())),
        _ => None,
    };
    if let Some((next, mut label)) = prompt {
        if matches!(action, "admin_credit" | "admin_editprice") {
            let base = db::run(&app.db, |c| setting(c, "base_currency")).await?;
            label.push_str(&format!(" {base}"));
        }
        remember(app, chat, json!({"next":next})).await;
        let parent = match action {
            "admin_addgroup" => "admin_groups".into(),
            "admin_adduser" | "admin_find" => "admin_users".into(),
            "admin_credit" => format!("admin_user:{id}"),
            _ => format!("admin_tariff:{id}"),
        };
        return Ok(menu(app, &label, vec![], &parent));
    }
    let retry = if action == "admin_ban" {
        let enabled = match args.get(2) {
            Some(&"1") => true,
            Some(&"0") => false,
            _ => bail!(Fault("invalid_request")),
        };
        policy::change_access(app, id, enabled).await?
    } else {
        0
    };
    let owned = app.clone();
    let cmd = command.to_string();
    let value = text.to_string();
    db::run(&app.db,move|c|{
        let app=&owned;
        let tr=|key:&str|translate(app,key);
        let args=cmd.split(':').collect::<Vec<_>>();
        let text=value.as_str();
        let mut buttons=vec![];
        let mut title:String;
        let mut parent=back.to_owned();
        let mut tab=args[0];
        let mut selected=id;
        let tx=c.transaction()?;
        let numeric=|i:usize|args.get(i).and_then(|x|x.parse::<i64>().ok()).unwrap_or_default();
        let fields=text.split('|').map(str::trim).collect::<Vec<_>>();
        let money=|v:&str|->Result<i64>{
            let value=v.replace(',',".").parse::<rust_decimal::Decimal>()?;
            let scaled=value.checked_mul(100.into()).ok_or(Fault("invalid_request"))?;
            require(scaled.fract().is_zero(),"invalid_request")?;
            Ok(i64::try_from(scaled)?)
        };
        match tab{
            "admin_sub_format"=>{
                match args.as_slice() {
                    [_] => (),
                    [_, format @ ("standard" | "json")] => set(&tx,"subscription_format",format)?,
                    _ => bail!(Fault("invalid_request")),
                }
            },
            "admin_flag"=>{
                let index=args.get(1).and_then(|v|v.parse::<usize>().ok()).ok_or(Fault("invalid_request"))?;
                let flag=*FLAGS.get(index).ok_or(Fault("invalid_request"))?;
                let on=setting(&tx,flag)?!="1";
                if flag=="coupon_lapsed_enabled"{coupons::toggle(&tx,on)?;}else{set(&tx,flag,if on{"1"}else{"0"})?;}
                tab=match index {
                    1|2=>"admin_web",3|4=>"admin_coupons_auto",18=>"admin_notifications",
                    _=>"admin_bot_settings",
                };
            },
            "admin_newgroup"=>{tx.execute("INSERT INTO tariff_groups(name) VALUES(?)",[text])?;tab="admin_groups";},
            "admin_newtariff"=>{
                require(fields.len()==7,"invalid_request")?;
                let (value,unit)=fields[1].split_once(' ').ok_or(Fault("invalid_request"))?;
                let duration=value.parse::<i64>()?;
                let days=match unit{"hour"=>0,"day"=>duration,"month"=>duration.checked_mul(30).context("duration")?,_=>bail!(Fault("invalid_request"))};
                let price=money(fields[2])?;
                let gb=fields[3].parse::<i64>()?;let ips=fields[4].parse::<i64>()?;
                require(!fields[0].is_empty()&&(0..=36500).contains(&duration)&&price>=0&&(0..=10000000).contains(&gb)&&(0..1000).contains(&ips)&&matches!(fields[6],"immediate"|"first_use")&&(duration>0||unit!="hour"&&fields[6]=="immediate"),"invalid_request")?;
                require(!one(&tx,"SELECT id FROM tariff_groups WHERE id=?",[fields[5].parse::<i64>()?])?.is_null(),"not_found")?;
                tx.execute("INSERT INTO tariffs(name,duration_days,duration_value,duration_unit,activation_mode,traffic_limit_gb,max_ips,price_minor,group_id,is_active) VALUES(?,?,?,?,?,?,?,?,?,1)",params![fields[0],days,duration,unit,if unit=="hour"{"first_use"}else{fields[6]},gb,ips,price,fields[5].parse::<i64>()?])?;
                tab="admin_tariffs";
            },
            "admin_settrial"=>{
                require(!one(&tx,"SELECT id FROM tariffs WHERE id=? AND is_deleted=0 AND system_type IS NULL",[id])?.is_null(),"tariff_unavailable")?;
                tx.execute("INSERT INTO trial_offers(tariff_id,is_primary,is_enabled) VALUES(?,1,1) ON CONFLICT(is_primary) WHERE is_primary=1 DO UPDATE SET tariff_id=excluded.tariff_id,is_enabled=1",[id])?;
                tab="admin_trials";
            },
            "admin_trialoff"=>{tx.execute("UPDATE trial_offers SET is_enabled=0",[])?;tab="admin_trials";},
            "admin_scope"=>{set(&tx,"trial_usage_scope",if setting(&tx,"trial_usage_scope")?=="once_per_user"{"once_per_group"}else{"once_per_user"})?;tab="admin_trials";},
            "admin_toggle_server"=>{tx.execute("UPDATE servers SET is_active=1-is_active WHERE id=?",[id])?;tab="admin_server";},
            "admin_groupserver"=>{
                let g=numeric(2);
                if tx.execute("DELETE FROM server_groups WHERE server_id=? AND group_id=?",[id,g])?==0{tx.execute("INSERT INTO server_groups VALUES(?,?)",[id,g])?;}
                tab="admin_server_groups";
            },
            "admin_toggle_tariff"=>{tx.execute("UPDATE tariffs SET is_visible=1-is_visible WHERE id=? AND system_type IS NULL AND is_deleted=0",[id])?;tab="admin_tariff";},
            "admin_tariffname"=>{tx.execute("UPDATE tariffs SET name=? WHERE id=? AND system_type IS NULL AND is_deleted=0",params![text,id])?;tab="admin_tariff";},
            "admin_tariffprice"=>{let price=money(text)?;require(price>=0,"invalid_request")?;tx.execute("UPDATE tariffs SET price_minor=?,sale_currency=NULL,sale_price_minor=NULL WHERE id=? AND system_type IS NULL AND is_deleted=0",[price,id])?;tab="admin_tariff";},
            "admin_newuser"=>{let tid=text.parse::<i64>()?;require((1..1i64<<52).contains(&tid),"invalid_request")?;require(one(&tx,"SELECT id FROM users WHERE telegram_id=?",[tid])?.is_null(),"conflict")?;selected=db::user(&tx,&json!({"id":tid}),"")?;tab="admin_user";},
            "admin_search"=>{selected=n(&one(&tx,"SELECT id FROM users WHERE merged_into_user_id IS NULL AND (telegram_id=?1 OR username=?2 COLLATE NOCASE OR '#'||id=?1 OR account_name=?1 COLLATE NOCASE OR EXISTS(SELECT 1 FROM vpn_keys k WHERE k.user_id=users.id AND (k.panel_email=?1 OR k.sub_id=?1 OR k.custom_name=?1 COLLATE NOCASE))) LIMIT 1",[text,text.trim_start_matches('@')])?["id"]);tab="admin_user";},
            "admin_ban"=>{tab="admin_user";},
            "admin_monthly"=>{tx.execute("UPDATE tariff_groups SET monthly_traffic_reset_enabled=? WHERE id=?",params![numeric(2)==1,id])?;tab="admin_group";},
            "admin_amount"=>{
                let delta=money(text)?;
                let before=n(&one(&tx,"SELECT personal_balance FROM users WHERE id=?",[id])?["personal_balance"]);
                let after=before.checked_add(delta).ok_or(Fault("invalid_request"))?;
                require(after>=0,"balance_insufficient")?;
                tx.execute("UPDATE users SET personal_balance=? WHERE id=?",[after,id])?;
                tx.execute("INSERT INTO balance_operations(user_id,operation_type,delta_cents,delta_minor,currency,balance_before,balance_after,source,performed_by) VALUES(?,?,?,?,?,?,?,'admin',?)",params![id,if delta>=0{"credit"}else{"debit"},delta,delta,setting(&tx,"base_currency")?,before,after,chat])?;
                tab="admin_user";
            },
            "admin_grant"=>{
                let t=one(&tx,"SELECT * FROM tariffs WHERE id=? AND is_deleted=0 AND system_type IS NULL",[numeric(2)])?;
                require(!t.is_null(),"tariff_unavailable")?;
                keys::draft(&tx,id,&t)?;tab="admin_user";
            },
            _=>{}
        }
        let base=setting(&tx,"base_currency")?;
        let amount=|minor|format!("{} {}",payment::amount(minor,&base),base);
        match tab{
            "admin_panel"=>{
                parent="".into();
                let stats=one(&tx,"SELECT (SELECT count(*) FROM users WHERE merged_into_user_id IS NULL) AS users,(SELECT count(*) FROM vpn_keys) AS keys,(SELECT count(*) FROM payments WHERE status='paid') AS payments,(SELECT count(*) FROM servers WHERE is_active=1) AS servers",[])?;
                title=format!("⚙️ <b>Админ-панель WTPN</b>\n\n🖥 Активных серверов — {}\n👥 Пользователей — {}\n🔑 Ключей — {}\n💳 Успешных оплат — {}",stats["servers"],stats["users"],stats["keys"],stats["payments"]);
                for (i,commands) in [["admin_servers","admin_payments"],["admin_users","admin_marketing"],["admin_bot_settings","admin_modules"]].into_iter().enumerate(){
                    buttons.push(commands.into_iter().enumerate().map(|(j,cmd)|btn(&tr(&format!("admin_misc.admin_main_menu_kb.{}",2*i+j+1)),cmd)).collect());
                }
                buttons.push(line("📧 Почта и рассылки","admin_email:campaigns"));
            },
            "admin_servers"=>{
                title=tr("admin_misc.admin_main_menu_kb.1");
                for row in rows(&tx,"SELECT id,name,is_active FROM servers ORDER BY id",[])?{buttons.push(line(&format!("{} {}",if row["is_active"]==1{"🟢"}else{"⚪"},name(&row)),&format!("admin_server:{}",row["id"])));}
                paginate(&mut buttons,"admin_servers",id);
                buttons.push(line(&tr("admin_servers.servers_list_kb.2"),"admin_addserver"));
            },
            "admin_server"=>{
                parent="admin_servers".into();
                let r=one(&tx,"SELECT name,host,port,panel_version,selected_inbound_ids,is_active,max_users FROM servers WHERE id=?",[id])?;
                if r.is_null(){return Ok(menu(app,"Сервер уже удалён.",vec![],"admin_servers"));}
                title=format!("<b>{}</b> · {}:{}\n3x-ui {} · {}",html(&name(&r)),html(s(&r["host"])),r["port"],html(s(&r["panel_version"])),html(s(&r["selected_inbound_ids"])));
                title.push_str(&format!("\nЛимит пользователей — {}",r["max_users"]));
                buttons.push(line("Проверить подключение и версию",&format!("admin_cfg:check:{id}")));
                buttons.push(line("🔄 Синхронизация и ноды",&format!("admin_sync:menu:{id}")));
                buttons.push(line("🔑 Подгрузить ключи из 3x-ui",&format!("admin_sync:reload:{id}")));
                buttons.push(vec![btn("Название",&format!("admin_field:srvname:{id}")),btn("Лимит",&format!("admin_field:capacity:{id}"))]);
                buttons.push(line("⚙️ Подключение к панели",&format!("admin_field:connection:{id}")));
                buttons.push(line("☑️ Инбаунды",&format!("admin_inbounds:{id}")));
                buttons.push(line(&tr(if r["is_active"]==1{"admin_servers.server_view_kb.2"}else{"admin_servers.server_view_kb.3"}),&format!("admin_toggle_server:{id}")));
                buttons.push(line(&tr("admin_servers.server_view_kb.4"),&format!("admin_server_groups:{id}")));
                buttons.push(line(&tr("admin_servers.server_view_kb.5"),&format!("admin_sync:remove:{id}")));
            },
            "admin_server_groups"=>{
                parent=format!("admin_server:{id}");
                title="📂 Тарифные группы сервера".into();
                for group in rows(&tx,"SELECT id,name,EXISTS(SELECT 1 FROM server_groups WHERE server_id=? AND group_id=tariff_groups.id) AS active FROM tariff_groups ORDER BY sort_order,id",[id])?{
                    buttons.push(line(&format!("{} 📂 {}",if group["active"]==1{"☑️"}else{"⬜"},name(&group)),&format!("admin_groupserver:{id}:{}",group["id"])));
                }
                paginate(&mut buttons,&format!("admin_server_groups:{id}"),if args[0]=="admin_groupserver" {0} else {numeric(2)});
            },
            "admin_payments"=>{
                title=tr("admin_misc.admin_main_menu_kb.2");
                buttons.push(line("💳 Платёжные системы","admin_providers"));
                for (idx,item) in [(4,"admin_groups"),(5,"admin_tariffs"),(6,"admin_rates"),(7,"admin_trials")]{buttons.push(line(&tr(&format!("admin_payments.payments_menu_kb.{idx}")),item));}
                buttons.push(line("📦 Докупка устройств и трафика","admin_addons"));
                buttons.push(line("🧾 Чеки ЮKassa для Telegram","admin_cfg:open:22"));
            },
            "admin_groups"=>{
                parent="admin_payments".into();
                title=tr("admin_payments.payments_menu_kb.4");
                for r in rows(&tx,"SELECT id,name FROM tariff_groups ORDER BY sort_order,id",[])?{
                    buttons.push(line(&format!("📂 #{} · {}",r["id"],name(&r)),&format!("admin_group:{}",r["id"])));
                }
                paginate(&mut buttons,"admin_groups",id);
                buttons.insert(0,line(&tr("admin_groups.groups_list_kb.1"),"admin_addgroup"));
            },
            "admin_group"=>{
                parent="admin_groups".into();
                let group=one(&tx,"SELECT name,monthly_traffic_reset_enabled,subscription_parent_group_id FROM tariff_groups WHERE id=?",[id])?;
                require(!group.is_null(),"not_found")?;
                title=format!("📂 <b>{}</b> · #{id}",html(&name(&group)));
                if let Some(g)=group["subscription_parent_group_id"].as_i64(){title.push_str(&format!("\nРодительская группа — #{g}"));}
                let active=group["monthly_traffic_reset_enabled"]==1;
                buttons.push(line(&tr("admin_groups.group_view_kb.1").replace("{p0}",if active{"🟢"}else{"⚪"}),&format!("admin_monthly:{id}:{}",if active{0}else{1})));
                buttons.push(line(&tr("admin_groups.group_view_kb.2"),&format!("admin_field:parent:{id}")));
                buttons.push(vec![btn("✏️ Название",&format!("admin_field:groupname:{id}")),btn("↕️ Порядок",&format!("admin_field:groupsort:{id}"))]);
            },
            "admin_tariffs"|"admin_trials"|"admin_pick"=>{
                parent="admin_payments".into();
                if tab=="admin_pick"{parent=format!("admin_user:{id}");}
                title=tr(if tab=="admin_trials"{"admin_payments.payments_menu_kb.7"}else{"admin_payments.payments_menu_kb.5"});
                let mut active_trial=None;
                if tab=="admin_trials" {
                    let trial=one(&tx,"SELECT t.id,t.name,g.name AS group_name FROM trial_offers o JOIN tariffs t ON t.id=o.tariff_id LEFT JOIN tariff_groups g ON g.id=t.group_id WHERE o.is_primary=1 AND o.is_enabled=1 AND t.is_deleted=0 AND t.system_type IS NULL",[])?;
                    active_trial=trial["id"].as_i64();
                    if active_trial.is_some(){
                        title.push_str(&format!("\n\n🟢 Включена · <b>{}</b>\n📂 Группа — {}",html(&name(&trial)),html(s(&trial["group_name"]))));
                    }else{
                        title.push_str("\n\n🔴 Отключена");
                    }
                    title.push_str("\n\nВыберите тариф для бесплатной выдачи. Цена указана для справки.");
                }
                for r in rows(&tx,"SELECT id,name,price_minor FROM tariffs WHERE is_deleted=0 AND system_type IS NULL ORDER BY display_order,id",[])?{
                    let data=match tab{"admin_trials"=>format!("admin_settrial:{}",r["id"]),"admin_pick"=>format!("admin_grant:{id}:{}",r["id"]),_=>format!("admin_tariff:{}",r["id"])};
                    let mark=if active_trial==Some(n(&r["id"])){"✅ "}else{""};
                    buttons.push(line(&format!("{mark}{} · {}",name(&r),amount(n(&r["price_minor"]))),&data));
                }
                if tab=="admin_pick" {
                    paginate(&mut buttons,&format!("admin_pick:{id}"),numeric(2));
                } else {
                    paginate(&mut buttons,tab,if tab==args[0]{id}else{0});
                }
                if tab=="admin_trials"{
                    if active_trial.is_some(){buttons.push(line("⏸ Отключить","admin_trialoff"));}
                    let scope=if setting(&tx,"trial_usage_scope")?=="once_per_user"{"Один раз на аккаунт"}else{"По разу в каждой группе тарифов"};
                    buttons.push(line(&format!("🔄 {scope}"),"admin_scope"));
                }
                if tab=="admin_tariffs"{buttons.push(line(&tr("admin_tariffs.tariffs_list_kb.1"),"admin_addtariff"));}
            },
            "admin_tariff"=>{
                parent="admin_tariffs".into();
                let t=one(&tx,"SELECT * FROM tariffs WHERE id=? AND is_deleted=0 AND system_type IS NULL",[id])?;
                if t.is_null(){return Ok(menu(app,"Тариф уже удалён или недоступен для изменения.",vec![],"admin_tariffs"));}
                title=format!("{} · {}\n{} {} · {} GB · {} IP",html(&name(&t)),amount(n(&t["price_minor"])),t["duration_value"].as_i64().unwrap_or(n(&t["duration_days"])),s(&t["duration_unit"]),t["traffic_limit_gb"],t["max_ips"]);
                title.push_str(&format!("\nГруппа #{} · {}\n{}",t["group_id"],if t["activation_mode"]=="first_use"{"С первого подключения"}else{"С момента покупки"},html(s(&t["description"]))));
                for group in [[("Срок","term"),("Трафик","quota"),("Устройства","devices")],[("Описание","desc"),("Группа","groupid"),("Порядок","position")]]{
                    buttons.push(group.into_iter().map(|(label,key)|btn(label,&format!("admin_field:{key}:{id}"))).collect());
                }
                buttons.push(vec![btn("✏️ Название",&format!("admin_editname:{id}")),btn("💳 Цена",&format!("admin_editprice:{id}"))]);
                buttons.push(line(&tr(if t["is_visible"]==1{"admin_tariffs.tariff_view_kb.2"}else{"admin_tariffs.tariff_view_kb.3"}),&format!("admin_toggle_tariff:{id}")));
                buttons.push(line("🗑 Удалить тариф",&format!("admin_confirmdel:{id}")));
            },
            "admin_users" if args.len()==1=>{
                title=tr("admin_misc.admin_main_menu_kb.3");
                let total:i64=tx.query_row("SELECT count(*) FROM users WHERE merged_into_user_id IS NULL",[],|r|r.get(0))?;
                buttons.push(line(&tr("admin_users.users_menu_kb.1").replace("{p0}",&total.to_string()),"admin_users:0:0"));
                buttons.push(line(&tr("admin_users.users_menu_kb.2"),"admin_find"));
                buttons.push(line("➕ Добавить пользователя","admin_adduser"));
                buttons.push(line("💬 Обращения в поддержку","admin_ticket:list"));
            },
            "admin_users"|"admin_filters"=>{
                let filters=tab=="admin_filters";
                let mask=u16::try_from(if filters{id}else{numeric(2)})?;
                (title,buttons)=audience::directory(app,&tx,filters,mask,id)?;
                parent=if filters {format!("admin_users:0:{mask}")}else{"admin_users".into()};
            },
            "admin_user"=>{
                let from_list=args[0]=="admin_user" && args.len()>=4;
                parent=if from_list {format!("admin_users:{}:{}",numeric(2),numeric(3))} else {"admin_users".into()};
                let u=one(&tx,"SELECT id,username,telegram_id,personal_balance,is_banned,is_bot_blocked,referral_coefficient FROM users WHERE id=? AND merged_into_user_id IS NULL",[selected])?;
                require(!u.is_null(),"not_found")?;
                title=format!("#{} · {} @{}\n💳 {}",u["id"],u["telegram_id"],html(s(&u["username"])),amount(n(&u["personal_balance"])));
                if app.cfg.free(){title=format!("#{} · {} @{}",u["id"],u["telegram_id"],html(s(&u["username"])));}
                if retry>0{title.push_str(&format!("\n⚠️ Ожидают синхронизации с 3x-ui — {retry}. Бот повторит запрос."));}
                if u["is_bot_blocked"]==1{title.push_str("\n⛔ Пользователь заблокировал бота");}
                for k in rows(&tx,"SELECT id,custom_name,expires_at FROM vpn_keys WHERE user_id=? ORDER BY id DESC",[selected])?{
                    buttons.push(line(&format!("🔑 #{} · {} · {}",k["id"],k["custom_name"].as_str().filter(|v|!v.is_empty()).unwrap_or("Подписка"),k["expires_at"].as_str().unwrap_or("∞")),&format!("admin_k:card:{selected}:{}",k["id"])));
                }
                let route=if from_list {format!("admin_user:{selected}:{}:{}",numeric(2),numeric(3))}else{format!("admin_user:{selected}")};
                paginate(&mut buttons,&route,if from_list {numeric(4)} else if args[0]=="admin_user"{numeric(2)}else{0});
                if app.cfg.free()&&setting(&tx,&format!("free_revoked_{selected}"))?=="1"{
                    buttons.push(line("Разрешить повторную выдачу",&format!("admin_k:restore:{selected}:0")));
                }
                if keys::available(&tx,selected)? { buttons.push(vec![btn("➕ По тарифу",&format!("admin_pick:{selected}")),btn("➕ Свой ключ",&format!("admin_k:issue:{selected}:0"))]); }
                let mut account=line("💰 Баланс",&format!("admin_credit:{selected}"));
                if n(&u["telegram_id"])>0{account.push(btn("💬 Переписка",&format!("admin_ticket:list:{selected}:0")));}
                buttons.push(account);
                buttons.push(line(&format!("Реферальный коэффициент ×{}",u["referral_coefficient"]),&format!("admin_k:coefficient:{selected}:0")));
                if !app.admins().contains(&n(&u["telegram_id"])) {
                    buttons.push(line("🗑 Удалить аккаунт",&format!("admin_remove:{selected}")));
                }
                buttons.push(line(&tr(if u["is_banned"]==1{"admin_users.user_view_kb.7"}else{"admin_users.user_view_kb.8"}),&format!("admin_ban:{selected}:{}",if u["is_banned"]==1{0}else{1})));
            },
            "admin_marketing"=>{
                buttons.push(line("📧 Почтовые и совместные рассылки","admin_email:campaigns"));
                title=tr("admin_misc.admin_main_menu_kb.4");
                for (index,cmd) in [(1,"admin_broadcast"),(2,"admin_refs"),(3,"admin_codes:promo"),(4,"admin_codes:coupon")]{buttons.push(line(&tr(&format!("admin_misc.marketing_menu_kb.{index}")),cmd));}
            },
            "admin_sub_format"=>{
                parent="admin_bot_settings".into();
                let current=subscriptions::Format::current(&tx)?;
                title=format!("<b>Формат подписки · {}</b>\n\nВыбор действует для всех пользователей при следующем запросе ссылки. Пересоздавать ключи не нужно.\n\nДля JSON включите JSON-подписки в 3x-ui на каждом сервере. Иначе ссылка на нём будет недоступна.",current.label());
                let mut choices=vec![];
                for (format, value) in [(subscriptions::Format::Standard,"standard"),(subscriptions::Format::Json,"json")] {
                    let mark=if format==current {"✅ "} else {""};
                    choices.push(btn(&format!("{mark}{}",format.label()),&format!("admin_sub_format:{value}")));
                }
                buttons.push(choices);
            },
            "admin_bot_settings"=>{
                buttons.push(line("📧 Почтовый сервер","admin_email"));
                if app.cfg.free(){buttons.push(line("❤️ Поддержка проекта","admin_donate"));}
                title=tr("admin_misc.admin_main_menu_kb.5");
                buttons.push(line(&tr("admin_settings.bot_settings_kb.2"),"admin_web"));
                buttons.push(line(&format!("🔗 Формат подписки · {}",subscriptions::Format::current(&tx)?.label()),"admin_sub_format"));
                buttons.push(line("📱 Устройства и сроки","admin_limits"));
                buttons.push(line("🔔 Уведомления","admin_notifications"));
                buttons.push(line(&tr("admin_settings.bot_settings_kb.5"),"admin_edit_texts"));
                buttons.push(line("⚙️ Параметры Telegram","admin_telegram"));
                buttons.push(line("🕘 Очистка неактивных аккаунтов","admin_cleanup:open"));
                buttons.push(line(&tr("admin_settings.bot_settings_kb.3"),"admin_backup"));
            },
            "admin_addons"|"admin_web"|"admin_limits"|"admin_notifications"|"admin_telegram"|"admin_coupons_auto"|"admin_ref_options"=>{
                (title,parent,buttons)=controls::section(&tx,tab)?;
            },
            _=>bail!(Fault("action_unavailable"))
        }
        tx.commit()?;Ok(menu(app,&title,buttons,&parent))
    }).await
}
