//! Store a Telegram-owned draft separately from the live poll. A single forwarded
//! master gives all voters the same results. Only bot-created polls can be closed.
use crate::*;
use telegram::{btn, call, page, remember};

const INVALID: &str = "action_unavailable";
pub fn saved(c: &Connection) -> Result<Value> {
    let v: Value = serde_json::from_str(&setting(c, "broadcast_message")?).unwrap_or_default();
    Ok(
        if v["kind"] == "poll" || !s(&v["text"]).is_empty() || !s(&v["photo_file_id"]).is_empty() {
            v
        } else {
            Value::Null
        },
    )
}
async fn save(app: &App, draft: &Value) -> Result<()> {
    let raw = serde_json::to_string(draft)?;
    db::run(&app.db, move |c| {
        let tx = c.transaction()?;
        set(&tx, "broadcast_message", &raw)?;
        tx.execute(
            "DELETE FROM settings WHERE key GLOB 'broadcast_confirm:*'",
            [],
        )?;
        tx.commit()?;
        Ok(())
    })
    .await
}

pub fn stop_button(nonce: &str) -> Value {
    btn(
        "🛑 Остановить рассылку",
        &format!("admin_mail_stop:{nonce}"),
    )
}
pub async fn control(app: &App, action: &str, nonce: &str) -> Result<Value> {
    require(!nonce.is_empty(), INVALID)?;
    let id = nonce.to_string();
    let back = vec![vec![btn("⬅️ К рассылкам", "admin_broadcast")]];
    if action == "admin_mail_stop" {
        db::run(&app.db, move |c| {
            require(
                !active(c)?.is_empty()
                    && c.execute(
                        "UPDATE rust_sending SET stopped=1 WHERE nonce=? AND stopped=0",
                        [id],
                    )? == 1,
                INVALID,
            )
        })
        .await?;
        return Ok(page(
            "🛑 Остановка запрошена. Дождитесь отчёта о доставке.",
            back,
        ));
    }
    let key = format!("rust_open_poll:{nonce}");
    let find = key.clone();
    let v = db::run(&app.db, move |c| {
        Ok(serde_json::from_str::<Value>(&setting(c, &find)?).unwrap_or_default())
    })
    .await?;
    require(
        app.cfg.admin_ids.contains(&n(&v["chat_id"])) && n(&v["message_id"]) > 0,
        INVALID,
    )?;
    call(app, "stopPoll", v).await?;
    db::run(&app.db, move |c| {
        c.execute("DELETE FROM settings WHERE key=?", [key])?;
        Ok(())
    })
    .await?;
    Ok(page("✅ Голосование закрыто.", back))
}

pub fn active(c: &Connection) -> Result<String> {
    c.execute_batch("CREATE TEMP TABLE IF NOT EXISTS rust_sending(admin INTEGER PRIMARY KEY,nonce TEXT UNIQUE NOT NULL,stopped INTEGER NOT NULL DEFAULT 0)")?;
    Ok(s(&one(c, "SELECT nonce FROM rust_sending LIMIT 1", [])?["nonce"]).to_string())
}

async fn relay(app: &App, method: &str, chat: i64, from: i64, mid: i64) -> Result<i64> {
    require(app.cfg.admin_ids.contains(&from) && mid > 0, INVALID)?;
    let out = call(
        app,
        method,
        json!({"chat_id":chat,"from_chat_id":from,"message_id":mid}),
    )
    .await?;
    let result = n(&out["message_id"]);
    require(result > 0 && out["poll"]["is_closed"] != true, INVALID)?;
    Ok(result)
}
async fn poll(app: &App, chat: i64, draft: &Value, preview: bool) -> Result<i64> {
    if draft["poll_source"] == "generated" {
        let options: Vec<Value> = draft["options"]
            .as_array()
            .ok_or(Fault(INVALID))?
            .iter()
            .map(|t| json!({"text":s(t)}))
            .collect();
        let mut payload = json!({"chat_id":chat,"question":draft["question"],"options":options,"type":draft["poll_type"],
             "is_anonymous":draft["is_anonymous"],"allows_multiple_answers":draft["allows_multiple_answers"]});
        if draft["poll_type"] == "quiz" {
            payload["correct_option_ids"] = json!([draft["correct_option_id"]]);
            if !s(&draft["explanation"]).is_empty() {
                payload["explanation"] = draft["explanation"].clone();
            }
        }
        let mid = n(&call(app, "sendPoll", payload).await?["message_id"]);
        require(mid > 0, INVALID)?;
        return Ok(mid);
    }
    let method = if !preview && draft["delivery_mode"] == "clean" {
        "copyMessage"
    } else {
        "forwardMessage"
    };
    relay(
        app,
        method,
        chat,
        n(&draft["draft_chat_id"]),
        n(&draft["draft_message_id"]),
    )
    .await
}

pub async fn prepare(app: &App, chat: i64, draft: &Value, nonce: &str) -> Result<i64> {
    if draft["kind"] != "poll" {
        return Ok(0);
    }
    let mid = poll(app, chat, draft, false).await?;
    if draft["delivery_mode"] != "preserve" {
        let key = format!("rust_open_poll:{nonce}");
        db::run(&app.db, move |c| {
            set(
                c,
                &key,
                &json!({"chat_id":chat,"message_id":mid}).to_string(),
            )
        })
        .await?;
    }
    Ok(mid)
}

async fn message(app: &App, tg: i64, material: &Value) -> Result<()> {
    let text = s(&material["text"]).to_owned();
    let text = if text.contains('%') {
        let rt = app.clone();
        db::run(&app.db,move|c|{
            let uid=n(&one(c,"SELECT id FROM users WHERE telegram_id=? AND merged_into_user_id IS NULL",[tg])?["id"]);
            require(uid>0,INVALID)?;
            Ok(s(&pages::render(c,&rt,uid,"broadcast_template",&json!({"content":text}))?["text"]).to_owned())
        }).await?
    } else {
        text
    };
    if s(&material["photo_file_id"]).is_empty() {
        call(
            app,
            "sendMessage",
            json!({"chat_id":tg,"text":text,"parse_mode":"HTML"}),
        )
        .await?;
    } else {
        call(app,"sendPhoto",json!({"chat_id":tg,"photo":material["photo_file_id"],"caption":text,"parse_mode":"HTML"})).await?;
    }
    Ok(())
}
pub async fn send(app: &App, tg: i64, chat: i64, material: &Value, master: i64) -> Result<()> {
    if master > 0 {
        relay(app, "forwardMessage", tg, chat, master).await?;
    } else if n(&material["copy_mid"]) > 0 {
        relay(app, "copyMessage", tg, chat, n(&material["copy_mid"])).await?;
    } else {
        message(app, tg, material).await?;
    }
    Ok(())
}

pub async fn preview(
    app: &App,
    chat: i64,
    args: &[&str],
    msg: &Value,
    previous: &Value,
    mask: u16,
    total: i64,
) -> Result<Value> {
    require(total > 0, INVALID)?;
    let back = vec![btn("⬅️ К рассылкам", "admin_broadcast")];
    let nonce = token(12);
    let mut draft;
    let mode = args.get(1).copied().unwrap_or_default();
    if args[0] == "admin_mail_saved" {
        draft = db::run(&app.db, |c| saved(c)).await?;
        require(!draft.is_null(), INVALID)?;
        if draft["kind"] == "poll" {
            poll(app, chat, &draft, true).await?;
        } else {
            if let Some(obj) = draft.as_object_mut() {
                obj.remove("copy_mid");
            }
            message(app, chat, &draft).await?;
        }
    } else {
        let selecting = args[0] == "admin_mail_poll";
        if selecting {
            require(
                matches!(mode, "preserve" | "clean")
                    && previous["pending"] == args.get(2).copied().unwrap_or("")
                    && !s(&previous["pending"]).is_empty(),
                "access_denied",
            )?;
        }
        let source = if selecting { &previous["source"] } else { msg };
        let mid = n(&source["message_id"]);
        require(
            mid > 0
                && source["successful_payment"].is_null()
                && source["has_protected_content"] != true,
            INVALID,
        )?;
        let p = &source["poll"];
        if p.is_object() {
            require(p["is_closed"] != true, INVALID)?;
            if !selecting && n(&p["total_voter_count"]) > 0 {
                remember(
                    app,
                    chat,
                    json!({"mask":mask,"source":{"message_id":mid,"poll":p},"pending":nonce}),
                )
                .await;
                return Ok(page(
                    "В опросе уже есть голоса. Выберите способ отправки.",
                    vec![
                        vec![btn(
                            "Начать с нуля",
                            &format!("admin_mail_poll:clean:{nonce}"),
                        )],
                        vec![btn(
                            "Сохранить голоса",
                            &format!("admin_mail_poll:preserve:{nonce}"),
                        )],
                        back,
                    ],
                ));
            }
            let keep = selecting && mode == "preserve";
            let id = relay(
                app,
                if keep {
                    "forwardMessage"
                } else {
                    "copyMessage"
                },
                chat,
                chat,
                mid,
            )
            .await?;
            draft = json!({"kind":"poll","delivery_mode":if keep{"preserve"}else{"clean"},"draft_chat_id":chat,
                "draft_message_id":id,"question":p["question"],"poll_type":p["type"],"is_anonymous":p["is_anonymous"],
                "allows_multiple_answers":p["allows_multiple_answers"],"total_voter_count":p["total_voter_count"]});
            save(app, &draft).await?;
        } else {
            let text = source["text"]
                .as_str()
                .unwrap_or_else(|| s(&source["caption"]));
            let photo = source["photo"]
                .as_array()
                .and_then(|a| a.last())
                .map(|v| s(&v["file_id"]))
                .unwrap_or_default();
            draft = json!({"kind":"message","text":html(text),"photo_file_id":photo});
            if !text.is_empty() || !photo.is_empty() {
                save(app, &draft).await?;
            }
            if text.contains('%') && (!photo.is_empty() || source["text"].is_string()) {
                message(app, chat, &draft).await?;
            } else {
                draft["copy_mid"] = json!(relay(app, "copyMessage", chat, chat, mid).await?);
            }
        }
    }
    remember(
        app,
        chat,
        json!({"material":draft,"mask":mask,"total":total,"nonce":nonce}),
    )
    .await;
    Ok(page(
        &format!("📢 Получателей {total}. Подтвердите отправку показанного сообщения."),
        vec![
            vec![btn(
                &format!("✅ Отправить ({total})"),
                &format!("admin_send:{nonce}"),
            )],
            back,
        ],
    ))
}
