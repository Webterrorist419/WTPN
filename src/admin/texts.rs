//! The four built-in bot messages and the two links in Help.
use super::*;
const BACK: &str = "admin_edit_texts";
const BAD: &str = "action_unavailable";
const KEYS: [&str; 4] = ["main", "help", "prepayment", "key_delivery"];

fn list(app: &App) -> Value {
    let mut kb = vec![];
    for (i, key) in KEYS.iter().chain(["news", "support"].iter()).enumerate() {
        let label = translate(app, &format!("system.edit_texts_menu.{}", i + 1));
        kb.push(line(&label, &format!("admin_text:{key}")));
    }
    kb.push(line("⬅️ Назад", "admin_bot_settings"));
    page(&translate(app, "system.edit_texts_menu.7"), kb)
}

// Entity offsets from Telegram are UTF-16 code units, including surrogate pairs.
fn formatted(msg: &Value, caption: bool) -> String {
    let (text, entities) = if caption {
        ("caption", "caption_entities")
    } else {
        ("text", "entities")
    };
    let raw = s(&msg[text]);
    let mut spans = vec![];
    for entity in msg[entities].as_array().into_iter().flatten() {
        let start = n(&entity["offset"]);
        let end = start.saturating_add(n(&entity["length"]));
        if start < 0 || end <= start || end > 4096 {
            continue;
        }
        let tag = match s(&entity["type"]) {
            "bold" => "b",
            "italic" => "i",
            "underline" => "u",
            "strikethrough" => "s",
            "code" => "code",
            "pre" => "pre",
            "spoiler" => "tg-spoiler",
            "blockquote" => "blockquote",
            "text_link" if imports::validate(s(&entity["url"])).is_ok() => "a",
            _ => continue,
        };
        let open = if tag == "a" {
            format!(
                "<a href=\"{}\">",
                html(s(&entity["url"])).replace('%', "&#37;")
            )
        } else {
            format!("<{tag}>")
        };
        spans.push((start, end, open, format!("</{tag}>")));
    }
    if spans.is_empty() {
        return html(raw);
    }
    spans.sort_by_key(|(start, end, _, _)| (*start, -*end));
    let mut result = String::new();
    let mut pos = 0;
    for ch in raw.chars() {
        for (start, _, open, _) in &spans {
            if *start == pos {
                result.push_str(open);
            }
        }
        result.push_str(&html(&ch.to_string()));
        pos += ch.len_utf16() as i64;
        for (_, end, _, close) in spans.iter().rev() {
            if *end == pos {
                result.push_str(close);
            }
        }
    }
    result
}
fn attachment(msg: &Value) -> Option<(&'static str, &str)> {
    for kind in ["animation", "video", "photo"] {
        let item = if kind == "photo" {
            msg[kind]
                .as_array()
                .and_then(|v| v.last())
                .unwrap_or(&Value::Null)
        } else {
            &msg[kind]
        };
        if let Some(id) = item["file_id"].as_str() {
            return Some((kind, id));
        }
    }
    None
}

fn message(c: &Connection, seed: &Value, key: &str, op: &str, msg: &Value) -> Result<Value> {
    require(KEYS.contains(&key), BAD)?;
    let row = one(
        c,
        "SELECT coalesce(text_custom,text_default) AS text,coalesce(image_custom,image_default,'') AS file,coalesce(media_type_custom,media_type_default,'') AS kind FROM pages WHERE page_key=? AND page_kind='core'",
        [key],
    )?;
    require(!row.is_null(), BAD)?;
    let mut text = s(&row["text"]).to_owned();
    let mut kind = s(&row["kind"]);
    let mut file = s(&row["file"]);
    let title_only = key == "key_delivery";
    if title_only {
        text = pages::delivery_title(c, seed)?;
        file = "";
    }
    let open = format!("admin_text:{key}");
    let nav = vec![line("⬅️ К сообщению", &open)];
    if op == "help" {
        let extra = match key {
            "main" | "prepayment" => "\n%tariffs% — список тарифов с ценами",
            _ => "",
        };
        let tip = if title_only {
            "Отправьте короткий заголовок над кнопками подписки."
        } else {
            "Отправьте текст, фото, видео или GIF. Новый текст сохраняет вложение. Вложение без подписи сохраняет текст."
        };
        return Ok(page(
            &format!(
                "{tip}\n\nИспользуйте форматирование Telegram.\n\n<b>Подстановки</b>\n%user_name% — имя\n%telegram_id% — Telegram ID\n%user_balance% — баланс{extra}"
            ),
            nav,
        ));
    }
    if op == "save" {
        let media = attachment(msg);
        if let Some((ty, id)) = media {
            if title_only {
                return Ok(page("Для заголовка подписки отправьте только текст.", nav));
            }
            kind = ty;
            file = id;
        } else if msg["text"].as_str().is_none() {
            return Ok(page("Отправьте текст или поддерживаемое вложение.", nav));
        }
        let updated = formatted(msg, media.is_some());
        if !updated.trim().is_empty() {
            text = updated;
        }
        if (title_only || !file.is_empty()) && text.encode_utf16().count() > 1024 {
            return Ok(page(
                "Сократите текст до 1024 символов с учётом форматирования.",
                nav,
            ));
        }
        if title_only {
            set(c, "telegram_delivery_title", &text)?;
        } else {
            c.execute("UPDATE pages SET text_custom=?,image_custom=?,media_type_custom=?,updated_at=CURRENT_TIMESTAMP WHERE page_key=?",params![text,file,kind,key])?;
        }
    } else if op == "remove" && !title_only {
        c.execute("UPDATE pages SET image_custom='',media_type_custom='',updated_at=CURRENT_TIMESTAMP WHERE page_key=?",[key])?;
        file = "";
    } else {
        require(op == "open", BAD)?;
    }
    let mut kb = vec![vec![
        btn("⬅️ Назад", BACK),
        btn("🈴 На главную", "cmd_back_main"),
    ]];
    if !file.is_empty() && !title_only {
        kb.push(line("🗑 Удалить медиа", &format!("{open}:remove")));
    }
    kb.push(line(
        "📝 Отправьте новое сообщение ⬇️",
        &format!("{open}:help"),
    ));
    let mut result = page(
        if text.is_empty() {
            "(пусто)"
        } else {
            &text
        },
        kb,
    );
    if !file.is_empty() && !title_only {
        result["media"] = json!({"kind":kind,"file":file});
    }
    Ok(result)
}
fn link(c: &Connection, key: &str, op: &str, input: &str) -> Result<(Value, Option<&'static str>)> {
    let (label, icon) = match key {
        "news" => ("Новости", "📢"),
        "support" => ("Поддержка", "💬"),
        _ => bail!(Fault(BAD)),
    };
    let row = one(
        c,
        "SELECT buttons_default,buttons_custom FROM pages WHERE page_key='help' AND page_kind='core'",
        [],
    )?;
    let id = format!("btn_{key}");
    let mut item = pages::page_buttons(&row)
        .into_iter()
        .find(|x| x["id"] == id)
        .ok_or(Fault(BAD))?;
    let open = format!("admin_text:{key}");
    let retry = |hint: &str| {
        (
            page(hint, vec![line("⬅️ Назад", &open)]),
            Some(if matches!(op, "url" | "saveurl") {
                "saveurl"
            } else {
                "savename"
            }),
        )
    };
    match op {
        "url" => return Ok(retry("Отправьте новую ссылку с https:// или http://.")),
        "name" => return Ok(retry("Отправьте новое название кнопки до 30 символов.")),
        "saveurl" => {
            if input.len() > 1024 || imports::validate(input).is_err() {
                return Ok(retry(
                    "Проверьте ссылку и отправьте её ещё раз с https:// или http://.",
                ));
            }
            item["action_type"] = json!("url");
            item["action_value"] = json!(input);
        }
        "savename" => {
            if input.is_empty() || input.chars().count() > 30 || input.chars().any(char::is_control)
            {
                return Ok(retry("Введите название от 1 до 30 символов в одну строку."));
            }
            item["label"] = json!(format!("{icon} {input}"));
        }
        "hide" | "show" => item["is_hidden"] = json!(op == "hide"),
        "open" => {}
        _ => bail!(Fault(BAD)),
    }
    if op != "open" {
        let mut edits = match row["buttons_custom"].as_str() {
            Some(v) if !v.is_empty() => serde_json::from_str::<Vec<Value>>(v)?,
            _ => vec![],
        };
        edits.retain(|b| b["id"] != id);
        edits.push(item.clone());
        c.execute(
            "UPDATE pages SET buttons_custom=?,updated_at=CURRENT_TIMESTAMP WHERE page_key='help'",
            [serde_json::to_string(&edits)?],
        )?;
    }
    let url = s(&item["action_value"]).replace(
        "%telegram_link_domain%",
        &setting(c, "telegram_link_domain")?,
    );
    let name = s(&item["label"]).trim_start_matches(icon).trim();
    let (status, toggle, action) = if item["is_hidden"] == true {
        ("Скрыта", "👁 Показать кнопку", "show")
    } else {
        ("Показывается", "👁 Скрыть кнопку", "hide")
    };
    Ok((
        page(
            &format!(
                "🔗 <b>{label}</b>\n\nСсылка — <code>{}</code>\nНазвание — {}\nСтатус — {status}",
                html(&url),
                html(name)
            ),
            vec![
                line("🔗 Изменить ссылку", &format!("{open}:url")),
                line(toggle, &format!("{open}:{action}")),
                line(&format!("✏️ Название · {name}"), &format!("{open}:name")),
                line("⬅️ Назад", BACK),
            ],
        ),
        None,
    ))
}

pub(super) async fn handle(
    app: &App,
    chat: i64,
    cmd: &str,
    msg: &Value,
    prev: Value,
) -> Result<Value> {
    if matches!(cmd, BACK | "admin_appearance") {
        return Ok(list(app));
    }
    let args = cmd.split(':').collect::<Vec<_>>();
    let key = *args.get(1).ok_or(Fault(BAD))?;
    let op = args.get(2).copied().unwrap_or("open");
    require(args.len() <= 3, BAD)?;
    if op.starts_with("save") {
        require(prev["next"] == cmd && msg["from"]["id"] == chat, BAD)?;
    }
    let is_text = KEYS.contains(&key);
    let mode = op.to_string();
    let target = key.to_string();
    let data = msg.clone();
    let seed = app.seed.clone();
    let (view, next) = db::run(&app.db, move |c| {
        let tx = c.transaction()?;
        let result = if is_text {
            (message(&tx, &seed, &target, &mode, &data)?, Some("save"))
        } else {
            link(&tx, &target, &mode, s(&data["text"]).trim())?
        };
        tx.commit()?;
        Ok(result)
    })
    .await?;
    if let Some(action) = next {
        remember(
            app,
            chat,
            json!({"next":format!("admin_text:{key}:{action}")}),
        )
        .await;
    }
    Ok(view)
}
