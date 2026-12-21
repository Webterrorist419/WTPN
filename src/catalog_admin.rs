use crate::*;
use telegram::{btn, page, remember};

pub async fn delete_tariff(
    app: &App,
    chat: i64,
    id: i64,
    args: &[&str],
    prev: &Value,
) -> Result<Value> {
    let confirm = args[0] == "admin_deletetariff";
    let stale = || {
        page(
            "Подтверждение устарело. Откройте тариф заново.",
            vec![vec![btn("К тарифам", "admin_tariffs")]],
        )
    };
    if confirm && !(prev["tariff"] == id && args.get(2).is_some_and(|p| *p == prev["proof"])) {
        return Ok(stale());
    }
    let expected = prev["revision"].clone();
    let (row, removed) = db::run(&app.db,move|c|{
        let tx=c.transaction()?;
        let row=one(&tx,"SELECT t.*,EXISTS(SELECT 1 FROM trial_offers WHERE tariff_id=t.id AND is_enabled=1) AS trial FROM tariffs t WHERE t.id=? AND t.system_type IS NULL AND t.is_deleted=0",[id])?;
        if !confirm || row.is_null() || expected != digest(row.to_string()) {
            return Ok((row,false));
        }
        tx.execute("UPDATE trial_offers SET is_enabled=0,tariff_id=CASE WHEN is_primary=1 THEN NULL ELSE tariff_id END WHERE tariff_id=?",[id])?;
        require(tx.execute("UPDATE tariffs SET is_deleted=1,is_visible=0,is_active=0 WHERE id=? AND is_deleted=0 AND system_type IS NULL",[id])?==1,"conflict")?;
        tx.commit()?;
        Ok((row,true))
    }).await?;
    if row.is_null() || (confirm && !removed) {
        return Ok(stale());
    }
    let name = html(s(&row["name"]));
    if removed {
        return Ok(page(
            &format!("✅ Тариф «{name}» удалён. Выданные подписки сохранены."),
            vec![vec![btn("К тарифам", "admin_tariffs")]],
        ));
    }
    let proof = token(9);
    remember(
        app,
        chat,
        json!({"tariff":id,"revision":digest(row.to_string()),"proof":proof}),
    )
    .await;
    let trial = if row["trial"] == 1 {
        "\n⚠️ Пробная выдача по этому тарифу отключится."
    } else {
        ""
    };
    Ok(page(
        &format!(
            "Удалить тариф «{name}»?{trial}\nВыданные подписки и история платежей сохранятся."
        ),
        vec![
            vec![btn(
                "✅ Да, удалить",
                &format!("admin_deletetariff:{id}:{proof}"),
            )],
            vec![btn("Отмена", &format!("admin_tariff:{id}"))],
        ],
    ))
}

fn positive(value: &str, max: i64) -> Result<i64> {
    let v = value.parse::<i64>()?;
    require((0..=max).contains(&v), "invalid_request")?;
    Ok(v)
}
fn group_parent(c: &Connection, id: i64, parent: i64) -> Result<()> {
    let mut seen = std::collections::BTreeSet::from([id]);
    let mut cur = parent;
    while cur > 0 {
        require(seen.insert(cur), "invalid_request")?;
        let row = one(
            c,
            "SELECT subscription_parent_group_id FROM tariff_groups WHERE id=?",
            [cur],
        )?;
        require(!row.is_null(), "not_found")?;
        cur = n(&row["subscription_parent_group_id"]);
    }
    require(
        c.execute(
            "UPDATE tariff_groups SET subscription_parent_group_id=? WHERE id=?",
            params![(parent > 0).then_some(parent), id],
        )? == 1,
        "not_found",
    )
}
fn save(c: &Connection, op: &str, id: i64, text: &str) -> Result<()> {
    require(id > 0 && !text.is_empty(), "invalid_request")?;
    let changed=match op{
        "groupname"|"srvname"=>{
            require(text.chars().count()<=100&&!text.chars().any(char::is_control),"invalid_request")?;
            c.execute(if op=="srvname"{"UPDATE servers SET name=? WHERE id=?"}else{"UPDATE tariff_groups SET name=? WHERE id=?"},params![text,id])?
        }
        "capacity"=>c.execute("UPDATE servers SET max_users=? WHERE id=?",[positive(text,10000000)?,id])?,
        "parent"=>return group_parent(c,id,positive(text,i64::MAX)?),
        "desc"=>{
            require(text.chars().count()<=1024,"invalid_request")?;
            c.execute("UPDATE tariffs SET description=? WHERE id=? AND system_type IS NULL AND is_deleted=0",params![if text=="-"{""}else{text},id])?
        }
        "groupid"=>{
            let dest=positive(text,i64::MAX)?;
            require(!one(c,"SELECT id FROM tariff_groups WHERE id=?",[dest])?.is_null(),"not_found")?;
            c.execute("UPDATE tariffs SET group_id=? WHERE id=? AND is_deleted=0 AND system_type IS NULL",[dest,id])?
        }
        "position"=>c.execute("UPDATE tariffs SET display_order=? WHERE id=? AND system_type IS NULL AND is_deleted=0",[positive(text,1000000)?,id])?,
        "groupsort"=>c.execute("UPDATE tariff_groups SET sort_order=? WHERE id=?",[positive(text,1000000)?,id])?,
        "quota"=>c.execute("UPDATE tariffs SET traffic_limit_gb=? WHERE id=? AND system_type IS NULL AND is_deleted=0",[positive(text,10000000)?,id])?,
        "devices"=>c.execute("UPDATE tariffs SET max_ips=? WHERE id=? AND system_type IS NULL AND is_deleted=0",[positive(text,999)?,id])?,
        "term"=>{
            let args=text.split_whitespace().collect::<Vec<_>>();
            require(args.len()==3,"invalid_request")?;
            let num=positive(args[0],36500)?;
            let days=match args[1]{"hour"=>0,"day"=>num,"month"=>num*30,_=>bail!(Fault("invalid_request"))};
            let mode=if args[1]=="hour"{"first_use"}else{args[2]};
            require(matches!(mode,"immediate"|"first_use")&&(mode=="immediate"||num>0),"invalid_request")?;
            c.execute("UPDATE tariffs SET duration_value=?,duration_unit=?,duration_days=?,activation_mode=? WHERE id=? AND is_deleted=0 AND system_type IS NULL",params![num,args[1],days,mode,id])?
        }
        _=>bail!(Fault("invalid_request"))
    };
    require(changed == 1, "not_found")
}
pub fn panel_url(raw: &str) -> Result<url::Url> {
    require(!raw.is_empty() && raw.len() <= 1024, "invalid_request")?;
    let input = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    let url = imports::validate(&input)?;
    require(
        url.port_or_known_default().is_some_and(|port| port > 0)
            && url.query().is_none()
            && url.fragment().is_none(),
        "invalid_request",
    )?;
    Ok(url)
}

fn bindings(c: &Connection, id: i64) -> Result<Vec<Value>> {
    rows(
        c,
        "SELECT id,panel_email,sub_id FROM vpn_keys WHERE server_id=? ORDER BY id",
        [id],
    )
}

async fn matches_panel(app: &App, v: &Value, keys: &[Value]) -> Result<bool> {
    let panel = panel::Panel::connect(app, v.clone()).await?;
    let clients = panel_sync::inventory(&panel).await?;
    Ok(keys.iter().all(|key| {
        clients
            .get(s(&key["panel_email"]))
            .is_some_and(|client| !s(&key["sub_id"]).is_empty() && client["subId"] == key["sub_id"])
    }))
}

pub async fn update_panel(app: &App, id: i64, original: Value, v: Value) -> Result<Value> {
    let back = |msg: &str| {
        page(
            msg,
            vec![vec![
                btn(
                    "Изменить подключение",
                    &format!("admin_field:connection:{id}"),
                ),
                btn("К серверу", &format!("admin_server:{id}")),
            ]],
        )
    };
    let same = panel::Panel::endpoint(&original) == panel::Panel::endpoint(&v);
    let mut keys = vec![];
    if !same {
        keys = db::run(&app.db, move |c| bindings(c, id)).await?;
        if !keys.is_empty() {
            match tokio::time::timeout(
                std::time::Duration::from_secs(30),
                matches_panel(app, &v, &keys),
            )
            .await
            {
                Ok(Ok(true)) => (),
                Ok(Ok(false)) => {
                    return Ok(back(
                        "На новой панели не совпадают клиенты или идентификаторы подписок. Подключение не изменено. Для другой панели добавьте отдельный сервер и перенесите ключи.",
                    ));
                }
                _ => {
                    return Ok(back(
                        "Не удалось сверить ключи. Проверьте доступ к списку клиентов 3x-ui. Прежнее подключение сохранено.",
                    ));
                }
            }
        }
    }
    let keep = same || !keys.is_empty();
    let saved=db::run(&app.db,move|c|{
        let tx=c.transaction()?;
        let srv=one(&tx,"SELECT * FROM servers WHERE id=?",[id])?;
        if srv!=original || (!same && (panel_sync::server_busy(&tx,id)? || bindings(&tx,id)?!=keys)) {
            return Ok(false);
        }
        tx.execute("UPDATE servers SET name=?,host=?,port=?,web_base_path=?,protocol=?,login=?,password=?,api_token=?,panel_version=?,panel_checked_at=CURRENT_TIMESTAMP,selected_inbound_ids=CASE WHEN ? THEN selected_inbound_ids ELSE '[]' END,inbound_group_id=CASE WHEN ? THEN inbound_group_id END WHERE id=?",
        params![s(&v["name"]),s(&v["host"]),n(&v["port"]),s(&v["web_base_path"]),s(&v["protocol"]),s(&v["login"]),s(&v["password"]),v["api_token"].as_str(),s(&v["panel_version"]),keep,keep,id])?;
        tx.commit()?;
        Ok(true)
    }).await?;
    if !saved {
        return Ok(back(
            "Настройки сервера изменились или идёт операция с ключами. Откройте карточку заново и повторите изменение.",
        ));
    }
    Ok(page(
        "✅ Подключение сохранено. Проверьте выбор инбаундов.",
        vec![vec![
            btn("Инбаунды", &format!("admin_inbounds:{id}")),
            btn("К серверу", &format!("admin_server:{id}")),
        ]],
    ))
}
pub async fn edit(app: &App, chat: i64, args: &[&str], msg: &Value, prev: &Value) -> Result<Value> {
    let op = *args.get(1).ok_or(Fault("invalid_request"))?;
    let id = args
        .get(2)
        .ok_or(Fault("invalid_request"))?
        .parse::<i64>()?;
    let (back, prompt) = match op {
        "groupname" => (format!("admin_group:{id}"), "Новое название группы"),
        "parent" => (
            format!("admin_group:{id}"),
            "Введите номер родительской группы. 0 отключает объединение подписок.",
        ),
        "groupsort" => (format!("admin_group:{id}"), "Порядковый номер группы"),
        "srvname" => (format!("admin_server:{id}"), "Новое название сервера"),
        "capacity" => (
            format!("admin_server:{id}"),
            "Максимальное число пользователей. 0 снимает ограничение.",
        ),

        "desc" => (
            format!("admin_tariff:{id}"),
            "Описание тарифа. Для очистки отправьте знак минус.",
        ),
        "term" => (format!("admin_tariff:{id}"), "Срок тарифа"),
        "quota" => (
            format!("admin_tariff:{id}"),
            "Лимит трафика в ГиБ. 0 снимает ограничение.",
        ),
        "devices" => (format!("admin_tariff:{id}"), "Лимит устройств от 0 до 999"),
        "position" => (
            format!("admin_tariff:{id}"),
            "Порядковый номер в списке тарифов",
        ),
        "groupid" => (format!("admin_tariff:{id}"), "Номер группы тарифа"),
        _ => bail!(Fault("invalid_request")),
    };
    let next = format!("admin_store:{op}:{id}");
    if args[0] == "admin_field" {
        remember(app, chat, json!({"next":next})).await;
        return Ok(page(prompt, vec![vec![btn("Отмена", &back)]]));
    }
    require(prev["next"] == next, "access_denied")?;
    let text = s(&msg["text"]).trim().to_string();
    let hint = match op {
        "capacity" if positive(&text, 10_000_000).is_err() => {
            Some("Введите целое число от 0 до 10 000 000. 0 снимает ограничение.")
        }
        "srvname"
            if text.is_empty() || text.chars().count() > 100 || text.contains(char::is_control) =>
        {
            Some("Введите название сервера одной строкой до 100 символов.")
        }
        _ => None,
    };
    if let Some(hint) = hint {
        remember(app, chat, json!({"next":next})).await;
        return Ok(page(hint, vec![vec![btn("Отмена", &back)]]));
    }
    let op = op.to_string();
    db::run(&app.db, move |c| {
        let tx = c.transaction()?;
        save(&tx, &op, id, &text)?;
        tx.commit()?;
        Ok(())
    })
    .await?;
    Ok(page(
        "✅ Изменения сохранены.",
        vec![vec![btn("⬅️ Назад", &back)]],
    ))
}
#[test]
fn tariff_group_and_server_settings() -> Result<()> {
    let c = db::open(Path::new(":memory:"), "ru")?;
    c.execute(
        "INSERT INTO tariff_groups(name) VALUES('additional'),('extra')",
        [],
    )?;
    group_parent(&c, 2, 1)?;
    group_parent(&c, 3, 2)?;
    assert!(group_parent(&c, 1, 3).is_err());
    assert!(group_parent(&c, 1, 1).is_err());
    assert!(group_parent(&c, 2, 404).is_err());
    c.execute(
        "INSERT INTO tariffs(name,duration_days,group_id) VALUES('QA',1,1)",
        [],
    )?;
    save(&c, "term", 2, "6 hour first_use")?;
    save(&c, "quota", 2, "5")?;
    save(&c, "devices", 2, "3")?;
    save(&c, "groupid", 2, "2")?;
    assert!(save(&c, "devices", 2, "-1").is_err());
    let t = one(&c, "SELECT * FROM tariffs WHERE id=2", [])?;
    assert_eq!(t["activation_mode"], "first_use");
    assert_eq!(t["group_id"], 2);
    assert_eq!(t["max_ips"], 3);
    assert_eq!(t["traffic_limit_gb"], 5);
    Ok(())
}
