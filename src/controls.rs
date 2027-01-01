//! Settings edited by administrators via Telegram. Use a fixed catalog: user-supplied
//! callback data must never become an arbitrary database field or setting name.
use crate::*;
use telegram::{btn, page, remember};
const BAD: &str = "invalid_request";
const FIELDS: &[(&str, &str, &str)] = &[
    ("device_limit_mode", "Ограничение устройств", "ip|hwid"),
    ("notification_days", "До истечения, дней", "0..365"),
    (
        "expired_key_panel_cleanup_delay_days",
        "Удаление из панели, дней",
        "0..3650",
    ),
    (
        "expired_key_retention_days",
        "Хранить истёкшие подписки, дней",
        "1..3650",
    ),
    ("account_cleanup_enabled", "Автоудаление аккаунтов", "0|1"),
    (
        "account_cleanup_days",
        "Без получения или продления подписки, дней",
        "1..3650",
    ),
    (
        "account_cleanup_interval",
        "Интервал очистки, дней",
        "1..3650",
    ),
    ("daily_tasks_time", "Время ежедневных задач", "HH:MM"),
    ("key_name_prefix", "Начало названия подписки", "text"),
    ("my_keys_item_template", "Шаблон списка подписок", "text"),
    (
        "telegram_reply_keyboard",
        "Нижние кнопки Telegram",
        "keyboard",
    ),
    ("notification_text", "Текст напоминания", "text"),
    (
        "traffic_notification_text",
        "Предупреждение о трафике",
        "text",
    ),
    (
        "support_claim_cleanup_mode",
        "После ответа в поддержке",
        "remove_button|delete_message",
    ),
    (
        "coupon_auto_discount_percent",
        "Скидка за покупку, %",
        "1..100",
    ),
    (
        "coupon_auto_lifetime_days",
        "Срок купона за покупку, дней",
        "1..3650",
    ),
    (
        "coupon_lapsed_discount_percent",
        "Скидка для возврата, %",
        "1..100",
    ),
    (
        "coupon_lapsed_delay_days",
        "Когда отправить купон, дней",
        "0..3650",
    ),
    (
        "coupon_lapsed_lifetime_days",
        "Срок купона для возврата, дней",
        "1..3650",
    ),
    ("web_ui_preset", "Оформление сайта", "clear|signal|friendly"),
    ("web_ui_theme", "Начальная тема", "light|dark"),
    (
        "web_ui_sync_interval_seconds",
        "Обновление сайта, сек.",
        "30..86400",
    ),
    ("", "", ""), // retired field 22, keep other callback IDs stable
    (
        "referral_attribution_window_hours",
        "Срок привязки реферала, часов",
        "1..8760",
    ),
    (
        "referral_new_ref_notifications_enabled",
        "Оповещение о реферале",
        "0|1",
    ),
    (
        "referral_purchase_notifications_enabled",
        "Оповещение о покупке реферала",
        "0|1",
    ),
    (
        "referral_new_ref_notification_text",
        "Текст о новом реферале",
        "text",
    ),
    (
        "referral_purchase_notification_text",
        "Текст о покупке реферала",
        "text",
    ),
    (
        "telegram_link_domain",
        "Домен ссылок Telegram",
        "t.me|telegram.me",
    ),
    (
        "referral_notification_levels",
        "Уведомления по уровням",
        "1|2|3|1,2|1,3|2,3|1,2,3",
    ),
    ("addon_device_price", "Цена за 1 устройство", "price"),
    ("addon_traffic_gb", "Размер пакета в ГБ", "1..100000"),
    ("addon_traffic_price", "Цена за пакет трафика", "price"),
];

// Keep field IDs stable for buttons sent before the menu was grouped.
fn field_parent(index: usize) -> &'static str {
    match index {
        0 | 2 | 3 | 7 => "admin_limits",
        1 | 11 | 12 => "admin_notifications",
        4..=6 => "admin_cleanup:open",
        8..=10 | 13 | 28 => "admin_telegram",
        14..=18 => "admin_coupons_auto",
        19..=21 => "admin_web",
        30..=32 => "admin_addons",
        23..=27 | 29 => "admin_ref_options",
        _ => "admin_bot_settings",
    }
}

fn display_value(raw: &str) -> &str {
    match raw {
        "0" => "Выкл.",
        "1" => "Вкл.",
        "ip" => "IP",
        "hwid" => "HWID",
        "light" => "Светлая",
        "dark" => "Тёмная",
        "remove_button" => "Убрать кнопку",
        "delete_message" => "Удалить сообщение",
        "clear" => "Clear",
        "signal" => "Signal",
        "friendly" => "Friendly",
        _ => raw,
    }
}

pub fn section(c: &Connection, tab: &str) -> Result<(String, String, Vec<Vec<Value>>)> {
    let (title, parent, flags): (_, _, &[(usize, &str)]) = match tab {
        "admin_addons" => ("📦 Докупка устройств и трафика", "admin_payments", &[]),
        "admin_limits" => ("📱 Устройства и сроки", "admin_bot_settings", &[]),
        "admin_notifications" => (
            "🔔 Уведомления",
            "admin_bot_settings",
            &[(18, "Уведомлять об удалении ключа")],
        ),
        "admin_web" => ("🌐 Настройки сайта", "admin_bot_settings", &[]),
        "admin_telegram" => ("⚙️ Параметры Telegram", "admin_bot_settings", &[]),
        "admin_coupons_auto" => (
            "🎫 Автоматические купоны",
            "admin_codes:coupon",
            &[(3, "Купон за покупку"), (4, "Купон для возврата")],
        ),
        "admin_ref_options" => ("🔗 Настройки рефералов", "admin_refs", &[]),
        _ => bail!(Fault(BAD)),
    };
    let mut kb = vec![];
    for &(id, label) in flags {
        let flag = admin::FLAGS
            .get(id)
            .filter(|k| !k.is_empty())
            .ok_or(Fault(BAD))?;
        let mark = if setting(c, flag)? == "1" {
            "🟢"
        } else {
            "⚪"
        };
        kb.push(vec![btn(
            &format!("{mark} {label}"),
            &format!("admin_flag:{id}"),
        )]);
    }
    for (i, (key, label, rule)) in FIELDS.iter().enumerate() {
        if key.is_empty() || field_parent(i) != tab {
            continue;
        }
        let v = setting(c, key)?;
        let text = if v.is_empty() || matches!(*rule, "keyboard" | "text") {
            label.to_string()
        } else {
            let shown = if rule.contains('|') && *key != "referral_notification_levels" {
                display_value(&v)
            } else {
                &v
            };
            format!("{label} · {shown}")
        };
        kb.push(vec![btn(&text, &format!("admin_cfg:open:{i}"))]);
    }
    let mut title = title.to_owned();
    if tab == "admin_addons" {
        title.push_str(&format!("\nЦены в {}. Оплата с баланса. Пустая цена или 0 отключает продажу. Для трафика укажите также размер пакета. Дополнительное устройство действует до продления подписки.",html(&setting(c,"base_currency")?)));
        if payment::methods(c, false, true)?.is_empty() {
            title.push_str("\n⚠️ Для пополнения баланса подключите платёжную систему.");
        }
    }
    Ok((title, parent.into(), kb))
}

fn validate(rule: &str, raw: &str) -> Result<String> {
    require(!raw.is_empty() && raw.chars().count() <= 3500, BAD)?;
    match rule {
        "HH:MM" => {
            chrono::NaiveTime::parse_from_str(raw, "%H:%M")?;
        }
        "text" => {}
        "keyboard" => {
            if raw == "-" {
                return Ok(String::new());
            }
            keyboard(raw)?;
        }
        _ if rule.contains('|') => require(rule.split('|').any(|v| v == raw), BAD)?,
        _ => {
            let (low, high) = rule.split_once("..").ok_or(Fault(BAD))?;
            let n = raw.parse::<i64>()?;
            require(
                (low.parse::<i64>()?..=high.parse::<i64>()?).contains(&n),
                BAD,
            )?;
            return Ok(n.to_string());
        }
    }
    Ok(raw.to_owned())
}
pub fn keyboard(raw: &str) -> Result<Value> {
    let parsed: Value = serde_json::from_str(raw)?;
    let rows = parsed["rows"].as_array().ok_or(Fault(BAD))?;
    let text = s(&parsed["message_text"]);
    require(
        !rows.is_empty()
            && rows.len() <= 100
            && !text.trim().is_empty()
            && text.chars().count() <= 4096,
        BAD,
    )?;
    let mut keys = vec![];
    let mut labels = json!({});
    for row in rows {
        let mut line = vec![];
        for item in row.as_array().ok_or(Fault(BAD))? {
            let label = s(&item["label"]).trim();
            let command = match s(&item["command"]) {
                "/start" => "cmd_back_main",
                "/help" => "cmd_help",
                "/id" => "cmd_show_id",
                "/mykeys" | "/my_keys" => "cmd_my_keys",
                "/buy" => "cmd_buy",
                "/support" => "cmd_support",
                _ => continue,
            };
            require(
                !label.is_empty()
                    && !label.contains(['\n', '\r'])
                    && label.chars().count() <= 64
                    && labels.get(label).is_none(),
                BAD,
            )?;
            labels[label] = json!(command);
            line.push(json!({"text":label}));
        }
        if !line.is_empty() {
            keys.push(line)
        }
    }
    require(!keys.is_empty(), BAD)?;
    Ok(
        json!({"labels":labels,"message":{"text":text,"reply_markup":{"keyboard":keys,"resize_keyboard":true}}}),
    )
}

async fn version(app: &App, server: &Value) -> Result<String> {
    panel::Panel::connect(app, server.clone())
        .await?
        .version()
        .await
}

async fn devices(app: &App, mode: &str) -> Result<Vec<String>> {
    let all = db::run(&app.db, |c| {
        rows(c, "SELECT * FROM servers WHERE is_active=1 ORDER BY id", [])
    })
    .await?;
    let mut problems = vec![];
    let mut versions = vec![];
    if mode == "hwid" {
        for srv in &all {
            let v = version(app, srv).await.unwrap_or_default();
            if api::version(&v) < [3, 7, 0] {
                problems.push(format!(
                    "{} · {}",
                    html(s(&srv["name"])),
                    if v.is_empty() {
                        "нет ответа".to_string()
                    } else {
                        html(&v)
                    }
                ));
            } else {
                versions.push((n(&srv["id"]), v))
            }
        }
    }
    if problems.is_empty() {
        let mode = mode.to_owned();
        db::run(&app.db,move|c|{
            let tx=c.transaction()?;
            require(rows(&tx,"SELECT * FROM servers WHERE is_active=1 ORDER BY id",[])?==all,"conflict")?;
            for (id,v) in versions{tx.execute("UPDATE servers SET panel_version=? WHERE id=?",params![v,id])?;}
            if setting(&tx,"device_limit_mode")?!=mode{
                set(&tx,"device_limit_mode",&mode)?;
                tx.execute("INSERT INTO rust_key_sync(key_id,access_dirty) SELECT k.id,1 FROM vpn_keys k WHERE k.server_id IS NOT NULL AND k.sub_id<>'' AND (k.expires_at IS NULL OR datetime(k.expires_at)>CURRENT_TIMESTAMP) ON CONFLICT(key_id) DO UPDATE SET access_dirty=1",[])?;
            }
            tx.commit()?;Ok(())
        }).await?;
    }
    Ok(problems)
}

pub async fn handle(
    app: &App,
    chat: i64,
    args: &[&str],
    msg: &Value,
    prev: &Value,
) -> Result<Value> {
    let op = args.get(1).copied().unwrap_or("list");
    let index = args
        .get(2)
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or_default();
    let back: String;
    let mut kb = vec![];
    let mut title: String;
    if op == "check" || op == "sync" {
        let id = i64::try_from(index)?;
        let srv = panel::server(app, id).await?;
        let panel = panel::Panel::connect(app, srv.clone()).await?;
        let info = panel.version().await?;
        let inbounds = panel.inbounds().await?;
        let enabled = panel::targets(&srv, &inbounds)?.len();
        title = format!(
            "✅ {} · 3x-ui {}\nИнбаунды — {enabled} из {}",
            html(s(&srv["name"])),
            html(&info),
            inbounds.len()
        );
        back = format!("admin_server:{id}");
        if op == "sync" {
            traffic::scan(app, srv).await?;
            title.push_str("\nИспользование трафика обновлено");
        } else {
            kb.push(vec![btn(
                "Обновить трафик",
                &format!("admin_cfg:sync:{id}"),
            )]);
        }
    } else {
        let &(key, label, rule) = FIELDS
            .get(index)
            .filter(|field| !field.0.is_empty())
            .ok_or(Fault(BAD))?;
        back = field_parent(index).into();
        title = format!("<b>{}</b>", html(label));
        let current = db::run(&app.db, move |c| setting(c, key)).await?;
        if rule == "keyboard" && matches!(op, "build" | "open") {
            return compose(app, chat, args, msg, prev, current).await;
        }
        if op == "open" {
            if rule.contains('|') {
                let choices: Vec<_> = rule
                    .split('|')
                    .map(|x| {
                        let name = if key == "referral_notification_levels" {
                            x
                        } else {
                            display_value(x)
                        };
                        let mark = if x == current { "🟢" } else { "⚪" };
                        btn(
                            &format!("{mark} {name}"),
                            &format!("admin_cfg:set:{index}:{x}"),
                        )
                    })
                    .collect();
                kb.extend(choices.chunks(2).map(|row| row.to_vec()));
            } else {
                if !current.is_empty() {
                    title.push_str(&format!(
                        "\n<code>{}</code>",
                        html(&current.chars().take(1000).collect::<String>())
                    ));
                }
                let hint = match rule {
                    "price" => "Введите цену в основной валюте или 0 для отключения.",
                    "text" => "Отправьте новый текст.",
                    _ => rule,
                };
                title.push_str(&format!("\n{hint}"));
                remember(
                    app,
                    chat,
                    json!({"next":format!("admin_cfg:save:{index}"),"before":current}),
                )
                .await;
            }
        } else {
            let raw = if op == "save" {
                require(
                    prev["next"] == format!("admin_cfg:save:{index}") && prev["before"] == current,
                    "conflict",
                )?;
                s(&msg["text"]).trim()
            } else {
                require(op == "set" && rule.contains('|'), BAD)?;
                args.get(3).copied().ok_or(Fault(BAD))?
            };
            let value = if rule == "price" {
                let base = db::run(&app.db, |c| setting(c, "base_currency")).await?;
                if raw == "0" {
                    raw.to_owned()
                } else {
                    payment::amount(payment::parse_amount(raw, &base).ok_or(Fault(BAD))?, &base)
                }
            } else {
                validate(rule, raw)?
            };
            if key == "device_limit_mode" {
                let failures = devices(app, &value).await?;
                if !failures.is_empty() {
                    return Ok(page(
                        &format!(
                            "Не удалось включить HWID. Нужна доступная 3x-ui версии 3.7.0 или новее.\n{}",
                            failures.join("\n")
                        ),
                        vec![vec![btn("⬅️ Назад", &back)]],
                    ));
                }
            } else {
                db::run(&app.db, move |c| {
                    require(setting(c, key)? == current, "conflict")?;
                    set(c, key, &value)
                })
                .await?;
            }
            title.push_str("\n✅ Сохранено");
        }
    }
    kb.push(vec![btn("⬅️ Назад", &back), telegram::home(app)]);
    Ok(page(&title, kb))
}

const ACTIONS: [(&str, &str); 6] = [
    ("Главное меню", "/start"),
    ("Помощь", "/help"),
    ("Мой ID", "/id"),
    ("Подписка", "/mykeys"),
    ("Купить", "/buy"),
    ("Поддержка", "/support"),
];
async fn compose(
    app: &App,
    chat: i64,
    args: &[&str],
    msg: &Value,
    prev: &Value,
    current: String,
) -> Result<Value> {
    let mut draft = json!({"message_text":"","rows":[]});
    let mut step = "intro";
    let mut warning = "";
    if args[1] == "build" {
        require(
            prev["before"] == current && prev["nonce"] == *args.get(3).ok_or(Fault(BAD))?,
            "conflict",
        )?;
        draft = prev["draft"].clone();
        step = s(&prev["step"]);
        let val = s(&msg["text"]).trim();
        match (*args.get(4).ok_or(Fault(BAD))?, step) {
            ("off", _) => draft = Value::Null,
            ("text", "intro") if val == "-" => draft = Value::Null,
            ("text", "intro") if val.starts_with('{') => {
                if keyboard(val).is_ok() {
                    draft = serde_json::from_str(val)?;
                } else {
                    warning = "Проверьте файл JSON.\n";
                }
            }
            ("text", "intro") => {
                if !val.is_empty() && val.chars().count() <= 4096 {
                    draft["message_text"] = json!(val);
                    step = "action";
                }
            }
            ("row", "preview") => step = "action",
            ("same", "preview") => step = "same",
            ("choose", "action" | "same") => {
                let idx = args.get(5).ok_or(Fault(BAD))?.parse::<usize>()?;
                let (label, cmd) = ACTIONS.get(idx).ok_or(Fault(BAD))?;
                let rows = draft["rows"].as_array_mut().ok_or(Fault(BAD))?;
                if step == "action" {
                    rows.push(json!([]));
                }
                rows.last_mut()
                    .and_then(Value::as_array_mut)
                    .ok_or(Fault(BAD))?
                    .push(json!({"label":label,"command":cmd}));
                step = "label";
            }
            ("text" | "default", "label") => {
                let mut candidate = draft.clone();
                let item = candidate["rows"]
                    .as_array_mut()
                    .and_then(|v| v.last_mut())
                    .and_then(Value::as_array_mut)
                    .and_then(|v| v.last_mut())
                    .ok_or(Fault(BAD))?;
                if args[4] == "text" {
                    item["label"] = json!(val);
                }
                if keyboard(&candidate.to_string()).is_ok() {
                    draft = candidate;
                    step = "preview";
                } else {
                    warning = "Нужна уникальная подпись от 1 до 64 символов.\n";
                }
            }
            ("undo", "preview" | "label") => {
                let rows = draft["rows"].as_array_mut().ok_or(Fault(BAD))?;
                let last = rows
                    .last_mut()
                    .and_then(Value::as_array_mut)
                    .ok_or(Fault(BAD))?;
                last.pop();
                if last.is_empty() {
                    rows.pop();
                }
                step = if rows.is_empty() { "intro" } else { "preview" };
            }
            ("back", "action" | "same") => {
                step = if draft["rows"] == json!([]) {
                    "intro"
                } else {
                    "preview"
                }
            }
            ("save", "preview") => {}
            _ => bail!(Fault(BAD)),
        }
        if draft.is_null()
            || step == "intro" && warning.is_empty() && val.starts_with('{')
            || args[4] == "save"
        {
            let value = if draft.is_null() {
                String::new()
            } else {
                let raw = draft.to_string();
                keyboard(&raw)?;
                raw
            };
            db::run(&app.db, move |c| {
                let key = "telegram_reply_keyboard";
                require(setting(c, key)? == current, "conflict")?;
                set(c, key, &value)
            })
            .await?;
            return Ok(page(
                "✅ Клавиатура сохранена.",
                vec![vec![btn("⬅️ Назад", "admin_telegram")]],
            ));
        }
    }
    let nonce = token(8);
    let cb = |op: &str| format!("admin_cfg:build:10:{nonce}:{op}");
    let mut kb = vec![];
    let mut text = format!("<b>Нижняя клавиатура</b>\n\n{warning}");
    match step {
        "intro" => {
            text.push_str(
                "Введите текст над кнопками, например «Меню». Можно также отправить готовый JSON.",
            );
            kb.push(vec![btn("Отключить клавиатуру", &cb("off"))]);
        }
        "action" | "same" => {
            text.push_str("Выберите действие кнопки.");
            for (i, (label, _)) in ACTIONS.iter().enumerate() {
                kb.push(vec![btn(label, &cb(&format!("choose:{i}")))]);
            }
            kb.push(vec![btn("⬅️ Назад", &cb("back"))]);
        }
        "label" => {
            text.push_str("Введите подпись кнопки или оставьте предложенную.");
            let item = draft["rows"]
                .as_array()
                .unwrap()
                .last()
                .unwrap()
                .as_array()
                .unwrap()
                .last()
                .unwrap();
            kb.push(vec![btn(s(&item["label"]), &cb("default"))]);
            kb.push(vec![btn("⬅️ Назад", &cb("undo"))]);
        }
        _ => {
            let view = keyboard(&draft.to_string())?;
            let mut preview = format!("{}\n", s(&draft["message_text"]));
            for row in view["message"]["reply_markup"]["keyboard"]
                .as_array()
                .unwrap()
            {
                for item in row.as_array().unwrap() {
                    preview.push_str(&format!("[ {} ] ", s(&item["text"])));
                }
                preview.push('\n');
            }
            text.push_str(&html(&preview.chars().take(700).collect::<String>()));
            kb.push(vec![
                btn("Добавить справа", &cb("same")),
                btn("Новый ряд", &cb("row")),
            ]);
            kb.push(vec![
                btn("Убрать последнюю", &cb("undo")),
                btn("✅ Сохранить", &cb("save")),
            ]);
        }
    }
    kb.push(vec![btn("❌ Отмена", "admin_telegram")]);
    remember(
        app,
        chat,
        json!({"before":current,"draft":draft,"step":step,"nonce":nonce,"next":cb("text")}),
    )
    .await;
    Ok(page(&text, kb))
}

#[test]
fn keyboard_controls() {
    assert!(validate("0..25", "26").is_err());
    assert!(validate("HH:MM", "30:01").is_err());
    let raw = json!({"message_text":"Меню","rows":[[{"label":"A","command":"/my_keys"},{"label":"B","command":"/admin"}]]});
    let config = keyboard(&raw.to_string()).unwrap();
    assert_eq!(config["labels"]["A"], "cmd_my_keys");
    assert!(config["labels"]["B"].is_null());
}
