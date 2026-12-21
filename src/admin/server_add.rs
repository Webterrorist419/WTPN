//! Telegram server setup. Only the checked draft can be submitted.
use super::{inbounds, line, menu, paginate};
use crate::*;
use panel::Panel;
use serde::{Deserialize, Serialize};
use telegram::{btn, page, remember};
use tokio::time::{Duration, timeout};

const STALE: &str = "action_unavailable";
const INPUT: &str = "admin_addsrv:input";
const CANCEL: &str = "admin_servers";

#[derive(Serialize, Deserialize)]
struct Draft {
    edit: Option<(i64, Value)>,
    api_key: bool,
    group: Option<(i64, String)>,
    fields: Vec<String>,
    checked_version: Option<String>,
    nonce: String,
}

fn methods(app: &App, edit: Option<i64>) -> Value {
    if let Some(id) = edit {
        return menu(
            app,
            "🔐 Изменение подключения. Выберите способ входа.",
            vec![
                line("🔑 По API-ключу", &format!("admin_addsrv:edit_token:{id}")),
                line(
                    "👤 Логин и пароль",
                    &format!("admin_addsrv:edit_login:{id}"),
                ),
            ],
            &format!("admin_server:{id}"),
        );
    }
    menu(
        app,
        "🔐 <b>Подключение сервера 3x-ui</b>\n\nВыберите способ входа в панель. Если включена двухфакторная аутентификация, используйте API-ключ.",
        vec![vec![
            btn("🔑 По API-ключу", "admin_addsrv:token"),
            btn("👤 Логин и пароль", "admin_addsrv:login"),
        ]],
        CANCEL,
    )
}

impl Draft {
    fn total(&self) -> usize {
        if self.api_key { 3 } else { 4 }
    }

    fn callback(&self, op: &str) -> String {
        format!("admin_addsrv:{op}:{}", self.nonce)
    }

    fn navigation(&self) -> Vec<Value> {
        vec![
            btn("⬅️ Назад", &self.callback("back")),
            btn("❌ Отмена", CANCEL),
        ]
    }

    fn summary(&self) -> String {
        let mut lines = vec![];
        if let Some((_, group)) = &self.group {
            lines.push(format!("📂 {}", html(group)));
        }
        if let Some(name) = self.fields.first() {
            lines.push(format!("🖥 <b>{}</b>", html(name)));
        }
        if let Some(raw) = self.fields.get(1)
            && let Ok(url) = catalog_admin::panel_url(raw)
        {
            lines.push(format!(
                "🌐 <code>{}</code>",
                html(&url.origin().ascii_serialization())
            ));
        }
        if self.fields.len() > 2 && !self.api_key {
            lines.push(format!("👤 <code>{}</code>", html(&self.fields[2])));
        }
        lines.join("\n")
    }

    fn prompt(&self, error: Option<&str>) -> Value {
        let step = self.fields.len();
        let hint = match step {
            0 => "Введите <b>название сервера</b>.\nНапример, Германия-1.",
            1 => {
                "Отправьте <b>адрес панели</b> вместе с путём входа.\nНапример, <code>https://vpn.example.org:2053/secret/</code>\nБез протокола используется HTTPS."
            }
            2 if self.api_key => "Отправьте <b>API-ключ</b> из настроек безопасности 3x-ui.",
            2 => "Введите <b>логин</b> для входа в панель.",
            _ => "Введите <b>пароль</b> для входа в панель.",
        };
        let warning = error.map(|msg| format!("❌ {msg}\n\n")).unwrap_or_default();
        page(
            &format!(
                "📝 <b>{}</b> · {}/{}\n{}\n\n{warning}{hint}",
                if self.edit.is_some() {
                    "Изменение подключения"
                } else {
                    "Добавление сервера"
                },
                step + 1,
                self.total(),
                self.summary()
            ),
            vec![self.navigation()],
        )
    }

    // Recognize a pasted connection line from earlier releases only at the
    // name step. Never echo it as a server name or trust its version field.
    fn input(&mut self, raw: &str) -> std::result::Result<(), &'static str> {
        if self.fields.is_empty() && raw.contains('|') {
            let values: Vec<_> = raw.split('|').map(str::trim).collect();
            if values.len() != self.total() + 1 {
                return Err(
                    "Введите только название или проверьте способ подключения и число полей.",
                );
            }
            for value in &values[..self.total()] {
                if let Err(error) = self.push(value) {
                    self.fields.clear();
                    return Err(error);
                }
            }
            return Ok(());
        }
        self.push(raw)
    }

    fn push(&mut self, raw: &str) -> std::result::Result<(), &'static str> {
        let step = self.fields.len();
        let text = if step == 3 { raw } else { raw.trim() };
        if text.trim().is_empty() || text.chars().any(char::is_control) || text.len() > 1024 {
            return Err("Отправьте непустое значение одной строкой.");
        }
        match step {
            0 if !(2..=100).contains(&text.chars().count()) => {
                return Err("Название должно содержать от 2 до 100 символов.");
            }
            1 if catalog_admin::panel_url(text).is_err() => {
                return Err(
                    "Проверьте адрес панели, порт и путь. Не добавляйте параметры, логин и пароль в ссылку.",
                );
            }
            2 if self.api_key && (text.len() < 8 || text.chars().any(char::is_whitespace)) => {
                return Err("API-ключ должен содержать минимум 8 символов без пробелов.");
            }
            2 if !self.api_key && text.chars().count() > 128 => {
                return Err("Логин слишком длинный.");
            }
            _ => {}
        }
        self.fields.push(text.to_owned());
        Ok(())
    }

    fn server(&self) -> Result<Value> {
        require(self.fields.len() == self.total(), STALE)?;
        let url = catalog_admin::panel_url(&self.fields[1])?;
        let path = format!("{}/", url.path().trim_end_matches('/'));
        let (login, password, token) = if self.api_key {
            ("", "", Some(&self.fields[2]))
        } else {
            (self.fields[2].as_str(), self.fields[3].as_str(), None)
        };
        Ok(
            json!({"name":self.fields[0],"protocol":url.scheme(),"host":url.host_str(),
            "port":url.port_or_known_default(),"web_base_path":path,"api_token":token,
            "login":login,"password":password,"panel_version":self.checked_version,
            "selected_inbound_ids":"[]"}),
        )
    }

    async fn groups(&mut self, app: &App, offset: i64) -> Result<Value> {
        let groups = db::run(&app.db, |c| {
            rows(
                c,
                "SELECT id,name FROM tariff_groups ORDER BY sort_order,id",
                [],
            )
        })
        .await?;
        if groups.is_empty() {
            return Ok(menu(
                app,
                "Сначала создайте тарифную группу.",
                vec![line("➕ Создать группу", "admin_addgroup")],
                CANCEL,
            ));
        }
        if groups.len() == 1 {
            self.group = Some((n(&groups[0]["id"]), s(&groups[0]["name"]).to_owned()));
            return Ok(self.prompt(None));
        }
        let mut kb: Vec<_> = groups
            .iter()
            .map(|g| {
                line(
                    s(&g["name"]),
                    &format!("{}:{}", self.callback("group"), g["id"]),
                )
            })
            .collect();
        paginate(&mut kb, &self.callback("groups"), offset);
        kb.push(self.navigation());
        Ok(page(
            "📂 <b>Тарифная группа сервера</b>\n\nВыберите группу для нового сервера.",
            kb,
        ))
    }

    async fn check(&mut self, app: &App, chat: i64) -> Result<Value> {
        self.checked_version = None;
        let srv = self.server()?;
        let pending = telegram::call(
            app,
            "sendMessage",
            json!({"chat_id":chat,"text":"⏳ Проверяю подключение к панели…"}),
        )
        .await
        .ok();
        let result = timeout(Duration::from_secs(30), probe(app, srv)).await;
        if let Some(id) = pending.as_ref().and_then(|v| v["message_id"].as_i64()) {
            let _ = telegram::call(
                app,
                "deleteMessage",
                json!({"chat_id":chat,"message_id":id}),
            )
            .await;
        }
        let retry = line("🔄 Проверить снова", &self.callback("retry"));
        let (message, action) = match result {
            Ok(Ok((version, stats))) => {
                let mode=db::run(&app.db,|c| setting(c,"device_limit_mode")).await?;
                if let Some(reason)=incompatible(&version,&mode) {
                    (format!("⚠️ 3x-ui {}\n{reason}",html(&version)), retry)
                } else {
                    let info=format!("✅ Подключение проверено · 3x-ui {}\n{stats}\n\nСохраните сервер и выберите инбаунды для подписок.",html(&version));
                    let info=if self.edit.is_none(){
                        format!("{info}\nБот автоматически подгрузит ключи существующих пользователей.")
                    }else{info};
                    self.checked_version=Some(version);
                    (info,line("✅ Сохранить",&self.callback("save")))
                }
            }
            Err(_) => ("⌛ Панель не ответила за 30 секунд. Проверьте адрес и доступность сервера.".into(),retry),
            Ok(Err(_)) => ("❌ Не удалось проверить подключение. Проверьте адрес и данные входа. Для двухфакторного входа нужен API-ключ.".into(),retry)
        };
        Ok(page(
            &format!("{}\n\n{message}", self.summary()),
            vec![action, self.navigation()],
        ))
    }
}

fn incompatible(version: &str, mode: &str) -> Option<&'static str> {
    let version = api::version(version);
    if version < [3, 3, 0] {
        Some("Для подключения нужна версия 3x-ui 3.3.0 или новее.")
    } else if mode == "hwid" && version < [3, 7, 0] {
        Some("Для управления устройствами по HWID нужна версия 3x-ui 3.7.0 или новее.")
    } else {
        None
    }
}

async fn probe(app: &App, srv: Value) -> Result<(String, String)> {
    let panel = Panel::connect(app, srv).await?;
    let version = panel.version().await?;
    if incompatible(&version, "ip").is_some() {
        return Ok((version, String::new()));
    }
    let count = panel
        .inbounds()
        .await?
        .iter()
        .filter(|v| panel::regular(v))
        .count();
    let mut stats = format!("Доступно инбаундов — {count}");
    // Optional stats must not block a working panel with limited permissions.
    let (online, traffic) = tokio::join!(
        timeout(
            Duration::from_secs(4),
            panel.call("POST", "/panel/api/clients/onlines", Value::Null)
        ),
        timeout(Duration::from_secs(4), panel_sync::total_traffic(&panel))
    );
    if let Ok(Ok(Value::Array(items))) = online {
        stats.push_str(&format!("\nСейчас онлайн — {}", items.len()));
    }
    if let Ok(Ok(bytes)) = traffic {
        stats.push_str(&format!("\nТрафик — {:.2} ГБ", bytes as f64 / 1073741824.0));
    }
    Ok((version, stats))
}

async fn save(app: &App, chat: i64, draft: Draft) -> Result<Value> {
    require(draft.checked_version.is_some(), STALE)?;
    let srv = draft.server()?;
    if let Some((id, old)) = draft.edit {
        return catalog_admin::update_panel(app, id, old, srv).await;
    }
    let (group, name) = draft.group.ok_or(Fault(STALE))?;
    let sid = db::run(&app.db, move |c| {
        let tx = c.transaction()?;
        let current = one(&tx, "SELECT name FROM tariff_groups WHERE id=?", [group])?;
        require(current["name"] == name, "conflict")?;
        let mode = setting(&tx, "device_limit_mode")?;
        require(
            incompatible(s(&srv["panel_version"]), &mode).is_none(),
            "conflict",
        )?;
        let insert = "INSERT INTO servers(name,host,port,protocol,web_base_path,api_token,
            panel_version,login,password,selected_inbound_ids,panel_checked_at)
            VALUES(?,?,?,?,?,?,?,?,?,'[]',CURRENT_TIMESTAMP)";
        tx.execute(
            insert,
            params![
                s(&srv["name"]),
                s(&srv["host"]),
                n(&srv["port"]),
                s(&srv["protocol"]),
                s(&srv["web_base_path"]),
                srv["api_token"].as_str(),
                s(&srv["panel_version"]),
                s(&srv["login"]),
                s(&srv["password"])
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO server_groups(server_id,group_id) VALUES(?,?)",
            [id, group],
        )?;
        tx.commit()?;
        Ok(id)
    })
    .await?;
    let report = server_keys::load(app, sid).await;
    match inbounds(
        app,
        chat,
        &["admin_inbounds", &sid.to_string()],
        &Value::Null,
    )
    .await
    {
        Ok(mut view) => {
            view["text"] = json!(format!(
                "✅ Сервер добавлен.\n{report}\nВыберите инбаунды для подписок.\n\n{}",
                s(&view["text"])
            ));
            Ok(view)
        }
        Err(_) => Ok(menu(
            app,
            &format!(
                "Сервер сохранён.\n{report}\nНе удалось получить список инбаундов. Повторите выбор перед выдачей подписок."
            ),
            vec![line(
                "☑️ Выбрать инбаунды",
                &format!("admin_inbounds:{sid}"),
            )],
            &format!("admin_server:{sid}"),
        )),
    }
}

pub(super) async fn handle(
    app: &App,
    chat: i64,
    args: &[&str],
    msg: &Value,
    prev: Value,
) -> Result<Value> {
    if let ["admin_field", "connection", id] = args {
        return Ok(methods(app, Some(id.parse()?)));
    }
    if args == ["admin_addserver"] {
        return Ok(methods(app, None));
    }
    let editing = matches!(args, [_, "edit_token" | "edit_login", _]);
    let mut draft = if editing || matches!(args, ["admin_addsrv", "token" | "login"]) {
        Draft {
            edit: if editing {
                let id = args[2].parse()?;
                Some((id, panel::server(app, id).await?))
            } else {
                None
            },
            api_key: matches!(args[1], "token" | "edit_token"),
            group: None,
            fields: vec![],
            checked_version: None,
            nonce: String::new(),
        }
    } else {
        serde_json::from_value::<Draft>(prev["add_server"].clone()).map_err(|_| Fault(STALE))?
    };
    if !editing && args.len() > 2 {
        require(args[2] == draft.nonce, STALE)?
    }
    draft.nonce = token(9);
    let view = match args {
        [_, "edit_token" | "edit_login", _] => draft.prompt(None),
        [_, "token" | "login"] => draft.groups(app, 0).await?,
        [_, "groups", _, number] if draft.group.is_none() => {
            draft.groups(app, number.parse()?).await?
        }
        [_, "group", _, number] if draft.group.is_none() => {
            let id = number.parse::<i64>()?;
            let group = db::run(&app.db, move |c| {
                one(c, "SELECT name FROM tariff_groups WHERE id=?", [id])
            })
            .await?;
            require(!group.is_null(), STALE)?;
            draft.group = Some((id, s(&group["name"]).to_owned()));
            draft.prompt(None)
        }
        [_, "back", _] => {
            draft.checked_version = None;
            if draft.fields.pop().is_some() {
                draft.prompt(None)
            } else if let Some((id, _)) = draft.edit {
                return Ok(methods(app, Some(id)));
            } else if draft.group.take().is_some() {
                let view = draft.groups(app, 0).await?;
                if draft.group.is_some() {
                    return Ok(methods(app, None));
                }
                view
            } else {
                return Ok(methods(app, None));
            }
        }
        [_, "input"]
            if prev["next"] == INPUT
                && (draft.group.is_some() || draft.edit.is_some())
                && draft.fields.len() < draft.total() =>
        {
            if !draft.fields.is_empty() || s(&msg["text"]).contains('|') {
                let _ = telegram::call(
                    app,
                    "deleteMessage",
                    json!({"chat_id":chat,"message_id":msg["message_id"]}),
                )
                .await;
            }
            match draft.input(s(&msg["text"])) {
                Err(error) => draft.prompt(Some(error)),
                Ok(()) if draft.fields.len() == draft.total() => draft.check(app, chat).await?,
                Ok(()) => draft.prompt(None),
            }
        }
        [_, "retry", _] if draft.checked_version.is_none() => draft.check(app, chat).await?,
        [_, "save", _] => return save(app, chat, draft).await,
        _ => bail!(Fault(STALE)),
    };
    let next = ((draft.group.is_some() || draft.edit.is_some())
        && draft.fields.len() < draft.total())
    .then_some(INPUT);
    remember(app, chat, json!({"next":next,"add_server":draft})).await;
    Ok(view)
}

#[test]
fn legacy_lines_and_panel_compatibility() -> Result<()> {
    let mut draft = Draft {
        edit: None,
        api_key: true,
        group: Some((1, "Test".into())),
        fields: vec![],
        nonce: String::new(),
        checked_version: None,
    };
    assert!(draft.input("name | ftp://bad | testsecret | 1.0").is_err());
    assert!(draft.fields.is_empty());
    assert!(
        draft
            .input("QA | host.test:2053/path | testsecret | 9.9")
            .is_ok()
    );
    let server = draft.server()?;
    assert_eq!(server["web_base_path"], "/path/");
    assert_eq!(server["port"], 2053);
    assert_eq!(server["protocol"], "https");
    assert!(server["panel_version"].is_null());
    assert!(!draft.summary().contains("testsecret"));
    assert!(incompatible("3.2.9", "ip").is_some());
    assert!(incompatible("3.3.0", "ip").is_none());
    assert!(incompatible("3.6.9", "hwid").is_some());
    assert!(incompatible("v3.7.0", "hwid").is_none());
    Ok(())
}
