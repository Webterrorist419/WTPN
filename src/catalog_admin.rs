use crate::*;
use telegram::{btn, page, remember};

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

pub async fn update_panel(app: &App, id: i64, original: Value, v: Value) -> Result<Value> {
    db::run(&app.db,move|c|{
            let tx=c.transaction()?;
            let srv=one(&tx,"SELECT * FROM servers WHERE id=?",[id])?;
            require(srv==original,"conflict")?;
            let same=["host","protocol","port","web_base_path"].iter().all(|k|v[*k]==srv[*k]);
            if !same{
                let conflicts=one(&tx,"SELECT 1 FROM vpn_keys WHERE server_id=? UNION ALL SELECT 1 FROM server_capacity_reservations WHERE server_id=? LIMIT 1",[id,id])?;
                require(conflicts.is_null(),"action_unavailable")?;
            }
            tx.execute("UPDATE servers SET name=?,host=?,port=?,web_base_path=?,protocol=?,login=?,password=?,api_token=?,panel_version=?,panel_checked_at=CURRENT_TIMESTAMP,selected_inbound_ids=CASE WHEN ? THEN selected_inbound_ids ELSE '[]' END WHERE id=?",
            params![s(&v["name"]),s(&v["host"]),n(&v["port"]),s(&v["web_base_path"]),s(&v["protocol"]),s(&v["login"]),s(&v["password"]),v["api_token"].as_str(),s(&v["panel_version"]),same,id])?;
            tx.commit()?;
            Ok(())
        }).await?;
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
    let op = op.to_string();
    let text = s(&msg["text"]).trim().to_string();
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
