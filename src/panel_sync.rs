//! Manual 3x-ui reconciliation. Each item must still match its preview, and
//! cleanup is a separate explicit operation from either direction of sync.
use crate::*;
use panel::Panel;
use std::collections::{BTreeMap, BTreeSet};
use telegram::{btn, page, remember};
const BAD: &str = "panel_unavailable";
const STALE: &str = "conflict";
static RUNNING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn managed(email: &str) -> bool {
    let Some((prefix, suffix)) = email.rsplit_once('_') else {
        return false;
    };
    (prefix.starts_with("user_") || prefix.starts_with("site_"))
        && matches!(suffix.len(), 5 | 10)
        && suffix.bytes().all(|b| b.is_ascii_hexdigit())
}

// Retain only the fields used for reconciliation. In particular /clients/list
// includes credentials which must never reach the import transaction.
fn collect_clients(list: &mut BTreeMap<String, Value>, items: Vec<Value>) -> Result<()> {
    for mut item in items {
        let email = s(&item["email"]).to_string();
        require(!email.is_empty(), BAD)?;
        let compact = json!({"email":email,"tgId":item["tgId"],"subId":item["subId"],"enable":item["enable"],"expiryTime":item["expiryTime"],"totalGB":item["totalGB"],
            "limitIp":item["limitIp"],"limitHwid":item["limitHwid"],"inboundIds":item["inboundIds"],"traffic":item["traffic"].take()});
        require(list.insert(email, compact).is_none(), BAD)?;
    }
    Ok(())
}

pub(crate) async fn import_inventory(panel: &Panel) -> Result<BTreeMap<String, Value>> {
    // ClientSlim from /list/paged omits tgId. Read the full list only when
    // importing ownership, without one extra request per account.
    let Value::Array(items) = panel
        .call("GET", "/panel/api/clients/list", Value::Null)
        .await?
    else {
        bail!(Fault(BAD));
    };
    let mut list = BTreeMap::new();
    collect_clients(&mut list, items)?;
    Ok(list)
}

pub(crate) async fn inventory(panel: &Panel) -> Result<BTreeMap<String, Value>> {
    let mut list = BTreeMap::new();
    for i in 1..=10000 {
        let mut data = panel
            .call(
                "GET",
                &format!("/panel/api/clients/list/paged?page={i}&pageSize=200"),
                Value::Null,
            )
            .await?;
        let total = data["filtered"]
            .as_u64()
            .or_else(|| data["total"].as_u64())
            .ok_or(Fault(BAD))?;
        let items = data["items"].as_array_mut().ok_or(Fault(BAD))?;
        require(!items.is_empty() || total == 0, BAD)?;
        collect_clients(&mut list, std::mem::take(items))?;
        if list.len() as u64 == total {
            return Ok(list);
        }
        require((list.len() as u64) < total, BAD)?;
    }
    bail!(Fault(BAD))
}
pub async fn total_traffic(panel: &Panel) -> Result<i64> {
    let clients = inventory(panel).await?;
    Ok(clients.values().fold(0_i64, |total, client| {
        let traffic = &client["traffic"];
        total
            .saturating_add(n(&traffic["up"]).max(0))
            .saturating_add(n(&traffic["down"]).max(0))
    }))
}
fn local(v: &Value) -> String {
    digest(
        json!([
            v["id"],
            v["user_id"],
            v["server_id"],
            v["sub_id"],
            v["panel_email"],
            v["is_banned"],
            v["deadline"],
            v["traffic_limit"],
            v["traffic_used"],
            v["carried"],
            v["max_ips"],
            v["max_ips_override"],
            v["first_use_duration_ms"],
            v["tariff_id"]
        ])
        .to_string(),
    )
}

fn remote(v: &Value) -> String {
    let a = Panel::client(v);
    digest(
        json!([
            a["email"],
            a["subId"],
            a["expiryTime"],
            a["totalGB"],
            a["enable"],
            n(&a["limitIp"]),
            n(&a["limitHwid"]),
            Panel::ids(v)
        ])
        .to_string(),
    )
}

fn changes(
    k: &Value,
    item: &Value,
    op: &str,
    hwid: bool,
    desired: &BTreeSet<i64>,
) -> Result<Option<Value>> {
    let kid = n(&k["id"]);
    let deadline = n(&k["deadline"]);
    let used = n(&k["traffic_used"]);
    let cap = n(&k["traffic_limit"]);
    let valid =
        (deadline == 0 || deadline > now()) && (cap == 0 || used < cap) && k["is_banned"] != 1;
    if s(&k["sub_id"]).is_empty() || k["first_use_duration_ms"].is_number() {
        return Ok(None);
    }
    let mut v = json!({"id":kid,"uid":k["user_id"],"local":local(k),"old":remote(item),"email":k["panel_email"],"sub":k["sub_id"]});
    if item.is_null() {
        if op == "missing" || op == "push" && valid && !desired.is_empty() {
            v["action"] = json!(if op == "missing" { "forget" } else { "create" });
            return Ok(Some(v));
        }
        return Ok(None);
    }
    if item["email"] != k["panel_email"] || item["subId"] != k["sub_id"] {
        return Err(Fault("panel_identity_changed").into());
    }
    let expiry = item["expiryTime"].as_i64().ok_or(Fault(BAD))?;
    let limit = item["totalGB"].as_i64().ok_or(Fault(BAD))?;
    if expiry < 0 || limit < 0 {
        return Ok(None);
    }
    let carried = n(&k["carried"]);
    match op {
        "pull" => {
            if deadline > 0 && deadline <= now() && expiry > 0 && expiry / 1000 <= now() {
                return Ok(None);
            }
            let stats = &item["traffic"];
            let traffic = stats["up"]
                .as_i64()
                .zip(stats["down"].as_i64())
                .filter(|(u, d)| *u >= 0 && *d >= 0)
                .map(|(up, down)| up.saturating_add(down).saturating_add(carried))
                .unwrap_or(used)
                .max(used);
            let quota = if limit > 0 {
                limit.saturating_add(carried)
            } else {
                0
            };
            if expiry / 1000 == deadline && quota == cap && traffic == used {
                return Ok(None);
            }
            v["action"] = json!("pull");
            v["expiry"] = json!(expiry);
            v["cap"] = json!(quota);
            v["used"] = json!(traffic);
            v["time_change"] = json!(expiry / 1000 != deadline);
            v["traffic_change"] = json!(quota != cap || traffic != used);
        }
        "push" => {
            if !valid || desired.is_empty() {
                return Ok(None);
            }
            let devices = k["max_ips_override"].as_i64().unwrap_or(n(&k["max_ips"]));
            let time = deadline != expiry / 1000;
            let quota = limit != cap.saturating_sub(carried).max(0);
            let settings = n(&item["limitIp"]) != if hwid { 0 } else { devices }
                || n(&item["limitHwid"]) != if hwid { devices } else { 0 };
            if !time
                && !quota
                && !settings
                && item["enable"] == true
                && &Panel::ids(item) == desired
            {
                return Ok(None);
            }
            v["action"] = json!("push");
            v["time_change"] = json!(time);
            v["traffic_change"] = json!(quota);
        }
        _ => return Ok(None),
    }
    Ok(Some(v))
}

fn unused(c: &Connection, email: &str, sub: &str) -> Result<bool> {
    Ok(!email.is_empty() && !sub.is_empty() && managed(email) && one(c,"SELECT 1 AS used FROM vpn_keys WHERE panel_email=?1 OR sub_id=?2
        UNION ALL SELECT 1 FROM rust_detached_keys WHERE panel_email=?1 OR sub_id=?2
        UNION ALL SELECT 1 FROM account_operations WHERE result_json IS NULL AND (instr(request_json,?1)>0 OR instr(request_json,?2)>0)
        UNION ALL SELECT 1 FROM panel_identity_renames WHERE state!='done' LIMIT 1",params![email,sub])?.is_null())
}
async fn preview(app: &App, sid: i64, op: &str) -> Result<Value> {
    let srv = panel::server(app, sid).await?;
    let server = digest(srv.to_string());
    let panel = Panel::connect(app, srv.clone()).await?;
    let clients = inventory(&panel).await?;
    let desired = if op == "push" {
        panel::targets(&srv, &panel.inbounds().await?)?
    } else {
        BTreeSet::new()
    };
    let op = op.to_string();
    db::run(&app.db,move|c|{
        let hwid=setting(c,"device_limit_mode")?=="hwid";
        let mut items=vec![];
        let (mut skipped,mut errors)=(0,0);
        if op=="orphan"{
            for (email,item) in clients{
                let sub=s(&item["subId"]);
                if unused(c,&email,sub)?{
                    items.push(json!({"action":"erase","email":email,"sub":sub,"old":remote(&item)}));
                }
            }
        }else{
            for row in rows(c,"SELECT id,user_id FROM vpn_keys WHERE server_id=? ORDER BY id",[sid])?{
                let kid=n(&row["id"]);
                if !lifecycle::available(c,kid)?{skipped+=1;continue}
                let k=api::owned(c,n(&row["user_id"]),kid)?;
                let email=s(&k["panel_email"]);
                if email.is_empty(){skipped+=1;continue}
                match changes(&k,clients.get(email).unwrap_or(&Value::Null),&op,hwid,&desired){
                    Ok(Some(item))=>items.push(item),
                    Ok(None)=>skipped+=1,
                    Err(_)=>errors+=1,
                }
            }
        }
        let count=items.len();
        // Never allow applying a row whose identity could not fit in the Telegram preview.
        let mut budget=2850usize;
        let shown=items.iter().take(50).take_while(|item|{
            let cost=html(s(&item["email"])).encode_utf16().count()+16;
            if cost>budget{return false}
            budget-=cost;
            true
        }).count();
        items.truncate(shown);
        Ok(json!({"items":items,"total":count,"server":server,"hwid":hwid,"inbounds":desired,"mode":op,"sid":sid,"skipped":skipped,"errors":errors}))
    }).await
}

async fn commit(app: &App, panel: &Panel, job: &Value) -> Result<()> {
    let (uid, id) = (n(&job["uid"]), n(&job["id"]));
    let email = s(&job["email"]);
    let sub = s(&job["sub"]);
    let _guard = keys::lock(uid).lock().await;
    let actual = panel.record(email).await?;
    require(remote(&actual) == job["old"], STALE)?;
    let task = job.clone();
    if job["action"] == "erase" {
        require(
            db::run(&app.db, move |c| {
                unused(c, s(&task["email"]), s(&task["sub"]))
            })
            .await?,
            STALE,
        )?;
        return panel.remove(email, sub).await;
    }
    let key=db::run(&app.db,move|c|{
        let tx=c.transaction()?;
        let k=api::owned(&tx,uid,id)?;
        require(local(&k)==task["local"] && lifecycle::available(&tx,id)?,STALE)?;
        if task["action"]=="forget"{
            lifecycle::forget(&tx,uid,id)?;
        }else if task["action"]=="pull"{
            tx.execute("UPDATE vpn_keys SET expires_at=CASE WHEN ?1=0 THEN NULL ELSE datetime(?1/1000,'unixepoch') END,
                traffic_limit=?2,traffic_used=max(coalesce(traffic_used,0),?3),traffic_updated_at=CURRENT_TIMESTAMP,panel_term_expiry_ms=?1,
                panel_term_checked_at=unixepoch() WHERE id=?4 AND user_id=?5",
                params![n(&task["expiry"]),n(&task["cap"]),n(&task["used"]),id,uid])?;
        }
        tx.commit()?;Ok(k)
    }).await?;
    if matches!(s(&job["action"]), "create" | "push") {
        lifecycle::provision(app, &key).await?;
        panel.sync(email, sub).await?;
    }
    Ok(())
}

// A replacement can still need the old server after vpn_keys has switched to the new one.
pub(crate) fn server_busy(c: &Connection, sid: i64) -> Result<bool> {
    Ok(!one(
        c,
        "SELECT 1 FROM server_capacity_reservations WHERE server_id=?1
        UNION ALL SELECT 1 FROM panel_identity_renames WHERE server_id=?1 AND state!='done'
        UNION ALL SELECT 1 FROM account_operations WHERE kind='key.replace' AND result_json IS NULL
          AND json_extract(request_json,'$.old_server')=?1 LIMIT 1",
        [sid],
    )?
    .is_null())
}

async fn remove_server(
    app: &App,
    chat: i64,
    sid: i64,
    args: &[&str],
    prev: &Value,
) -> Result<Value> {
    let force = args[1] == "force";
    let force_confirm = args[1] == "force_confirm";
    let confirm = matches!(args[1], "drop" | "force");
    let card = format!("admin_server:{sid}");
    let reply =
        |text: &str, back: &str| page(text, vec![vec![btn("⬅️ Назад", back), telegram::home(app)]]);
    let stale = "Подтверждение устарело или сервер изменился. Откройте карточку заново.";
    if confirm
        && !(prev["sid"] == sid
            && (prev["force"] == true) == force
            && args.get(3).is_some_and(|p| *p == prev["proof"]))
    {
        return Ok(reply(stale, "admin_servers"));
    }
    let expected = prev["remove"].clone();
    let (srv, revision, keys, count, busy) = db::run(&app.db, move |c| {
        let tx = c.transaction()?;
        let srv = one(&tx, "SELECT * FROM servers WHERE id=?", [sid])?;
        let keys=rows(&tx,"SELECT id,user_id,panel_email,sub_id FROM vpn_keys WHERE server_id=? ORDER BY id",[sid])?;
        let count=keys.len();
        let revision=digest(serde_json::to_vec(&(&srv,&keys))?);
        let busy = server_busy(&tx, sid)? || !one(&tx,
            "SELECT 1 FROM vpn_keys k JOIN users u ON u.id=k.user_id WHERE k.server_id=? AND (
                u.deletion_pending=1 OR EXISTS(SELECT 1 FROM account_operations a WHERE a.user_id=k.user_id
                    AND a.kind LIKE 'key.%' AND a.result_json IS NULL AND json_extract(a.request_json,'$.inputs.key_id')=k.id)
                OR EXISTS(SELECT 1 FROM rust_key_sync s WHERE s.key_id=k.id AND s.reset_stage='admin-remove')
            ) LIMIT 1",[sid])?.is_null();
        Ok((srv, revision, keys, count, busy))
    })
    .await?;
    if srv.is_null() {
        return Ok(reply("Сервер уже удалён.", "admin_servers"));
    }
    let name = html(s(&srv["name"]));
    if force_confirm {
        let proof = token(12);
        remember(
            app,
            chat,
            json!({"remove":revision,"sid":sid,"proof":proof,"force":true}),
        )
        .await;
        return Ok(page(
            &format!(
                "Принудительно удалить сервер «{name}»? Сервер и локальные привязки будут удалены без запросов к 3x-ui. Оставшиеся на панели клиенты могут продолжить работать."
            ),
            vec![
                vec![btn(
                    "Принудительно удалить",
                    &format!("admin_sync:force:{sid}:{proof}"),
                )],
                vec![btn("Отмена", &card)],
            ],
        ));
    }
    if !force && busy {
        return Ok(reply(
            "На сервере есть незавершённые операции с ключами. Дождитесь их завершения и повторите удаление.",
            &card,
        ));
    }
    if confirm && expected != revision {
        return Ok(reply(stale, &card));
    }
    if confirm {
        if !force && count > 0 {
            let panel = match Panel::connect(app, panel::server(app, sid).await?).await {
                Ok(panel) => panel,
                Err(_) => {
                    return Ok(page(
                        &format!(
                            "Не удалось подключиться к панели 3x-ui. Сервер «{name}» не удалён."
                        ),
                        vec![
                            vec![btn(
                                "Принудительно удалить",
                                &format!("admin_sync:force_confirm:{sid}"),
                            )],
                            vec![btn("Отмена", &card)],
                        ],
                    ));
                }
            };
            for key in &keys {
                let email = s(&key["panel_email"]);
                let sub = s(&key["sub_id"]);
                if email.is_empty() {
                    continue;
                }
                if panel.remove(email, sub).await.is_err() {
                    return Ok(page(
                        &format!(
                            "Не удалось удалить сервер обычным способом: ошибка API панели 3x-ui. Сервер «{name}» не удалён."
                        ),
                        vec![
                            vec![btn(
                                "Принудительно удалить",
                                &format!("admin_sync:force_confirm:{sid}"),
                            )],
                            vec![btn("Отмена", &card)],
                        ],
                    ));
                }
            }
        }
        let removed = db::run(&app.db, move |c| {
            let tx = c.transaction()?;
            server_keys::detach(&tx, sid, count)?;
            tx.execute(
                "DELETE FROM panel_identity_renames WHERE server_id=? AND state='done'",
                [sid],
            )?;
            require(
                tx.execute("DELETE FROM servers WHERE id=?", [sid])? == 1,
                STALE,
            )?;
            tx.commit()?;
            Ok(true)
        })
        .await?;
        if removed {
            return Ok(reply(
                &format!(
                    "✅ Сервер «{name}» удалён из бота. Отвязано ключей — {count}. Подписки и платежи сохранены.{}",
                    if force {
                        " Принудительное удаление выполнено без запросов к панели 3x-ui. Оставшиеся на панели клиенты могут продолжить работать."
                    } else {
                        " Привязанные клиенты удалены через API панели 3x-ui."
                    }
                ),
                "admin_servers",
            ));
        }
    }
    let proof = token(12);
    remember(
        app,
        chat,
        json!({"remove":revision,"sid":sid,"proof":proof}),
    )
    .await;
    let warning = if count > 0 {
        format!(
            "\nПривязано ключей — {count}. Бот автоматически отвяжет их и сохранит подписки и платежи.\n⚠️ Обычное удаление также удалит привязанных клиентов в 3x-ui. Чтобы оставить их на панели, выберите принудительное удаление."
        )
    } else {
        "\nПанель 3x-ui и её клиенты сохранятся.".to_owned()
    };
    Ok(page(
        &format!("Удалить сервер «{name}» из бота?{warning}"),
        vec![
            vec![btn(
                "🗑 Да, удалить сервер",
                &format!("admin_sync:drop:{sid}:{proof}"),
            )],
            vec![btn(
                "Принудительно удалить",
                &format!("admin_sync:force_confirm:{sid}"),
            )],
            vec![btn("Отмена", &card)],
        ],
    ))
}

pub async fn handle(app: &App, chat: i64, args: &[&str], prev: &Value) -> Result<Value> {
    let sid = args
        .get(2)
        .and_then(|v| v.parse::<i64>().ok())
        .ok_or(Fault(BAD))?;
    let op = args.get(1).copied().unwrap_or_default();
    let mut kb = vec![];
    let mut back = format!("admin_server:{sid}");
    let title = match op {
        "reload" => server_keys::load(app, sid).await,
        "menu" => {
            for (label, action) in [
                ("Статус нод", "nodes"),
                ("Из бота в панель", "push"),
                ("Из панели в бот", "pull"),
                ("Лишние клиенты панели", "orphan"),
                ("Отсутствующие клиенты", "missing"),
                ("Удалить сервер", "remove"),
            ] {
                kb.push(vec![btn(label, &format!("admin_sync:{action}:{sid}"))]);
            }
            "🔄 Синхронизация с 3x-ui\nИзменения применяются после предпросмотра.".into()
        }
        "nodes" => {
            let p = Panel::connect(app, panel::server(app, sid).await?).await?;
            let result = p.call("GET", "/panel/api/nodes/list", Value::Null).await;
            let mut text = "Ноды 3x-ui".to_string();
            if let Ok(Value::Array(nodes)) = result {
                text.push_str(&format!(" · {}", nodes.len()));
                for node in nodes.iter().take(35) {
                    let status = node["status"]
                        .as_str()
                        .unwrap_or(if node["online"] == true {
                            "online"
                        } else {
                            "—"
                        });
                    text.push_str(&format!(
                        "\n#{} · {} · {}",
                        n(&node["id"]),
                        html(s(&node["name"])),
                        html(status)
                    ));
                }
            } else {
                text.push_str("\nПанель не предоставила список нод.")
            }
            text
        }
        "remove" | "drop" | "force" | "force_confirm" => {
            return remove_server(app, chat, sid, args, prev).await;
        }
        "pull" | "push" | "orphan" | "missing" => {
            let mut plan = preview(app, sid, op).await?;
            let list = plan["items"].as_array().unwrap();
            let count = |field: &str| list.iter().filter(|v| v[field] == true).count();
            let create = list.iter().filter(|v| v["action"] == "create").count();
            let mut text = format!(
                "🔎 Предпросмотр · сервер #{sid}\nВыбрано {} из {}. Без изменений или пропущено {}. Несовпадений {}.",
                list.len(),
                plan["total"],
                plan["skipped"],
                plan["errors"]
            );
            if !list.is_empty() {
                let remove = matches!(op, "orphan" | "missing");
                let label = if remove {
                    text.push_str(if op=="orphan"{"\nУдаление клиентов 3x-ui без привязки. Убедитесь, что панель не используется другим ботом."}else{"\nУдаление записей подписок из бота. История оплат сохранится."});
                    "Подтвердить удаление"
                } else {
                    text.push_str(&format!(
                        "\nСоздать {create}, обновить {}. Меняется срок у {}, трафик у {}.",
                        list.len() - create,
                        count("time_change"),
                        count("traffic_change")
                    ));
                    "✅ Применить изменения"
                };
                for row in list {
                    let email = html(s(&row["email"]));
                    if text.chars().count() + email.chars().count() > 3880 {
                        break;
                    }
                    text.push_str(&format!("\n<code>{email}</code>"));
                }
                let proof = token(12);
                let mut button = btn(label, &format!("admin_sync:apply:{sid}:{proof}"));
                if remove {
                    button["style"] = json!("danger")
                }
                kb.push(vec![button]);
                plan["proof"] = json!(proof);
                remember(app, chat, plan).await;
            }
            back = format!("admin_sync:menu:{sid}");
            text
        }
        "apply" => {
            let _guard = RUNNING
                .try_lock()
                .map_err(|_| Fault("temporarily_unavailable"))?;
            require(
                prev["sid"] == sid
                    && args.get(3).is_some_and(|x| *x == prev["proof"])
                    && prev["items"].is_array(),
                STALE,
            )?;
            let plan = preview(app, sid, s(&prev["mode"])).await?;
            require(
                ["hwid", "inbounds", "server"]
                    .iter()
                    .all(|k| plan[*k] == prev[*k]),
                STALE,
            )?;
            let srv = panel::server(app, sid).await?;
            require(plan["server"] == digest(srv.to_string()), STALE)?;
            let panel = Panel::connect(app, srv).await?;
            let (mut done, mut skipped, mut errors) = (0, 0, 0);
            for job in prev["items"].as_array().unwrap() {
                if !plan["items"].as_array().unwrap().contains(job) {
                    skipped += 1;
                    continue;
                }
                if commit(app, &panel, job).await.is_ok() {
                    done += 1
                } else {
                    errors += 1
                }
            }
            back = format!("admin_sync:menu:{sid}");
            format!(
                "Синхронизация завершена.\nПрименено {done}. Пропущено {skipped}. Ошибок {errors}."
            )
        }
        _ => bail!(Fault(BAD)),
    };
    kb.push(vec![btn("⬅️", &back), telegram::home(app)]);
    Ok(page(&title, kb))
}

#[test]
fn import_preserves_usage_and_ownership() -> Result<()> {
    let key = json!({"id":1,"sub_id":"abc","panel_email":"user_a_12345","traffic_limit":100,"traffic_used":80,"deadline":now()+86400});
    let mut row = json!({"subId":"abc","email":"user_a_12345","expiryTime":0,"totalGB":0,"traffic":{"up":1,"down":5}});
    let changes_for = |r: &Value| changes(&key, r, "pull", false, &BTreeSet::new());
    let update = changes_for(&row)?.unwrap();
    assert_eq!(update["used"], 80);
    assert_eq!(update["cap"], 0);
    row["subId"] = json!("wrong");
    assert!(changes_for(&row).is_err());
    assert!(managed("site_23_deadf") && !managed("foreign") && !managed("user_someone"));
    Ok(())
}
