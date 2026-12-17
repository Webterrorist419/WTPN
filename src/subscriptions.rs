use crate::*;
use panel::{Panel, integer, truth};
use std::collections::{BTreeMap, BTreeSet};
use url::Url;
const INVALID: &str = "subscription_url_invalid";
const AMBIGUOUS: &str = "subscription_ambiguous";
const GROUP: &str = "subscription_group_unavailable";
const CHANGED: &str = "subscription_changed";
static IMPORT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn parse(raw: &str) -> Result<Url> {
    require(
        raw.len() <= 2048 && !raw.chars().any(|c| c <= ' ' || c == '\\'),
        INVALID,
    )?;
    let v = Url::parse(raw).map_err(|_| Fault(INVALID))?;
    require(
        matches!(v.scheme(), "https" | "http")
            && v.host().is_some()
            && v.username().is_empty()
            && v.password().is_none()
            && v.query().is_none()
            && v.fragment().is_none(),
        INVALID,
    )?;
    Ok(v)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Standard,
    Json,
}

impl Format {
    pub fn current(c: &Connection) -> Result<Self> {
        Ok(if setting(c, "subscription_format")? == "json" {
            Self::Json
        } else {
            Self::Standard
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Standard => "Обычная",
            Self::Json => "JSON",
        }
    }

    // Prefer the public URI. Direct panel addresses also remain valid for import.
    fn bases(self, options: &Value, server: &Value) -> Vec<String> {
        let mut bases = vec![];
        if !truth(&options["subEnable"])
            || (self == Self::Json && !truth(&options["subJsonEnable"]))
        {
            return bases;
        }
        let (uri, path) = match self {
            Self::Standard => ("subURI", "subPath"),
            Self::Json => ("subJsonURI", "subJsonPath"),
        };
        let advertised = s(&options[uri]).trim().trim_end_matches('/');
        if !advertised.is_empty() {
            bases.push(advertised.to_owned());
        }
        let path = s(&options[path]).trim().trim_matches('/');
        if self == Self::Json && path.is_empty() {
            return bases;
        }
        let tls = !s(&options["subCertFile"]).is_empty() && !s(&options["subKeyFile"]).is_empty();
        let proto = if tls { "https" } else { "http" };
        let port = integer(&options["subPort"]);
        let suffix = if port == 0 || port == if tls { 443 } else { 80 } {
            String::new()
        } else {
            format!(":{port}")
        };
        for domain in [s(&options["subDomain"]), s(&server["host"])] {
            if domain.is_empty() {
                continue;
            }
            let host = if domain.contains(':') && !domain.starts_with('[') {
                format!("[{domain}]")
            } else {
                domain.to_owned()
            };
            bases.push(
                format!("{proto}://{host}{suffix}/{path}")
                    .trim_end_matches('/')
                    .to_owned(),
            );
        }
        bases
    }

    pub fn url(self, options: &Value, server: &Value, sub: &str) -> Result<String> {
        let bases = self.bases(options, server);
        let base = bases.first().ok_or(Fault("panel_unavailable"))?;
        let url = format!("{base}/{sub}");
        parse(&url)?;
        Ok(url)
    }
}

// Submitted URLs only identify a configured panel. No connection is made to the supplied host.
async fn matches(panel: &Panel, address: &Url, sub: &str) -> Result<bool> {
    let options = panel
        .call("POST", "/panel/api/setting/all", Value::Null)
        .await?;
    Ok([Format::Standard, Format::Json]
        .into_iter()
        .flat_map(|format| format.bases(&options, &panel.server))
        .any(|base| parse(&format!("{base}/{sub}")).is_ok_and(|v| &v == address)))
}
struct Member {
    record: Value,
    inbound_ids: BTreeSet<i64>,
    used: i64,
    devices: i64,
}
async fn members(panel: &Panel, sub: &str, hwid: bool) -> Result<Vec<Member>> {
    let mut names = BTreeSet::new();
    let mut found = BTreeMap::new();
    for page in 1..=10000 {
        let v = panel
            .call(
                "GET",
                &format!("/panel/api/clients/list/paged?page={page}&pageSize=200"),
                Value::Null,
            )
            .await?;
        let items = v["items"].as_array().ok_or(Fault("panel_unavailable"))?;
        for item in items {
            let email = s(&item["email"]);
            require(
                !email.is_empty() && names.insert(email.to_lowercase()),
                AMBIGUOUS,
            )?;
            if item["subId"] == sub {
                found.insert(email.to_owned(), item.clone());
            }
        }
        let count = v["filtered"].as_u64().or(v["total"].as_u64());
        if items.is_empty() || count.map_or(items.len() < 200, |n| names.len() as u64 >= n) {
            break;
        }
        require(page < 10000, "panel_unavailable")?;
    }
    require(!found.is_empty(), "subscription_not_found")?;
    let mut members = vec![];
    for (name, item) in found {
        let raw = panel.record(&name).await?;
        let row = Panel::client(&raw);
        let ids = Panel::ids(&raw);
        require(row["email"] == name && row["subId"] == sub, CHANGED)?;
        let traffic = |v: &Value| v["up"].as_i64()?.checked_add(v["down"].as_i64()?);
        let used = match traffic(&item["traffic"]).or_else(|| traffic(&item)) {
            Some(used) => used,
            None => traffic(
                &panel
                    .call(
                        "GET",
                        &format!("/panel/api/clients/traffic/{}", panel::encode(&name)),
                        Value::Null,
                    )
                    .await?,
            )
            .ok_or(Fault("panel_traffic_unavailable"))?,
        };
        let devices = integer(&row[if hwid { "limitHwid" } else { "limitIp" }]);
        require(
            used >= 0
                && integer(&row["totalGB"]) >= 0
                && (0..=999).contains(&devices)
                && ids.first().is_some_and(|x| *x > 0),
            AMBIGUOUS,
        )?;
        members.push(Member {
            record: row.clone(),
            inbound_ids: ids,
            used,
            devices,
        });
    }
    Ok(members)
}

fn insert(
    c: &Connection,
    uid: i64,
    user: &Value,
    tariff: i64,
    server: i64,
    m: &Member,
    endpoint: &str,
) -> Result<i64> {
    let row = &m.record;
    let (name, sub, total) = (s(&row["email"]), s(&row["subId"]), integer(&row["totalGB"]));
    let raw = integer(&row["expiryTime"]);
    let expiry = if raw < 0 {
        (now() * 1000).checked_sub(raw).ok_or(Fault(AMBIGUOUS))?
    } else {
        raw
    };
    let deadline = if expiry == 0 {
        None
    } else {
        Some(
            chrono::DateTime::from_timestamp_millis(expiry)
                .ok_or(Fault(AMBIGUOUS))?
                .format("%Y-%m-%d %H:%M:%S%.6f")
                .to_string(),
        )
    };
    let number:i64=c.query_row("UPDATE users SET last_key_number=coalesce(last_key_number,0)+1 WHERE id=? RETURNING last_key_number",[uid],|r|r.get(0))?;
    let label = format!("{} {number}", setting(c, "key_name_prefix")?);
    c.execute("INSERT INTO vpn_keys(user_id,server_id,tariff_id,panel_email,sub_id,custom_name,expires_at,traffic_used,traffic_limit,traffic_limit_override,max_ips_override,traffic_updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,CURRENT_TIMESTAMP)",params![uid,server,tariff,name,sub,label,deadline,m.used,total,total,m.devices])?;
    let kid = c.last_insert_rowid();
    let target = format!(
        "{}{}",
        identity::prefix(user),
        &uuid::Uuid::new_v4().simple().to_string()[..10]
    );
    let mut snapshot = json!({"version":2,"endpoint":endpoint,"source":"subscription_link","record":row,"inbound_ids":m.inbound_ids,"sub_id":sub,"traffic_used":m.used,"device_limit":m.devices});
    if raw < 0 {
        snapshot["expiry_time_ms"] = json!(expiry);
    }
    c.execute("INSERT INTO panel_identity_renames(key_id,user_id,server_id,old_email,new_email,sub_id,snapshot_json,created_at) VALUES(?,?,?,?,?,?,?,unixepoch())",params![kid,uid,server,name,target,sub,snapshot.to_string()])?;
    Ok(kid)
}

pub async fn import(app: &App, uid: i64, body: Value) -> Result<Value> {
    let address = parse(s(&body["url"]))?;
    let sub = address.path().rsplit('/').next().unwrap_or("").to_owned();
    require(
        !sub.is_empty()
            && sub.len() <= 256
            && sub
                .bytes()
                .all(|v| v.is_ascii_alphanumeric() || b"._-".contains(&v)),
        INVALID,
    )?;
    let mut group = n(&body["group_id"]);
    require(
        body.get("group_id").is_none() || group > 0,
        "invalid_request",
    )?;
    let _guard = IMPORT.try_lock().map_err(|_| Fault("panel_busy"))?;
    let _account = keys::lock(uid).lock().await;
    let (servers,hwid)=db::run(&app.db,move|c|{
        let count:i64=c.query_row("INSERT INTO auth_rate_limits VALUES(?,unixepoch(),1) ON CONFLICT(bucket) DO UPDATE SET count=CASE WHEN window_start+60<=unixepoch() THEN 1 ELSE count+1 END,window_start=CASE WHEN window_start+60<=unixepoch() THEN unixepoch() ELSE window_start END RETURNING count",[format!("subscription_import:{uid}")],|r|r.get(0))?;
        require(count<=10,"rate_limited")?;
        Ok((rows(c,"SELECT * FROM servers ORDER BY id",[])?,setting(c,"device_limit_mode")?=="hwid"))
    }).await?;
    let mut endpoints = BTreeSet::new();
    let mut matched = None;
    for server in &servers {
        if !endpoints.insert(Panel::endpoint(server)) {
            continue;
        }
        let panel = Panel::connect(app, server.clone()).await?;
        if matches(&panel, &address, &sub).await? {
            require(matched.is_none(), AMBIGUOUS)?;
            matched = Some(panel);
        }
    }
    let panel = matched.ok_or(Fault("subscription_not_found"))?;
    let endpoint = Panel::endpoint(&panel.server);
    let list = members(&panel, &sub, hwid).await?;
    let inbounds = panel.inbounds().await?;
    let result=db::run(&app.db,move|c|{
        let tx=c.transaction()?;
        let user=one(&tx,"SELECT id,username,telegram_id FROM users WHERE id=? AND is_banned=0 AND deletion_pending=0 AND merged_into_user_id IS NULL",[uid])?;
        require(!user.is_null(),"access_denied")?;
        require(servers==rows(&tx,"SELECT * FROM servers ORDER BY id",[])? && hwid==(setting(&tx,"device_limit_mode")?=="hwid"),CHANGED)?;
        let mut scopes=BTreeMap::new();
        let mut existing=vec![];
        let emails=json!(list.iter().map(|m|s(&m.record["email"])).collect::<Vec<_>>()).to_string();
        for server in servers.iter().filter(|x|Panel::endpoint(x)==endpoint){
            let sid=n(&server["id"]);
            existing.extend(rows(&tx,"SELECT k.id,k.user_id,t.group_id,k.sub_id,k.panel_email,r.new_email FROM vpn_keys k JOIN tariffs t ON k.tariff_id=t.id LEFT JOIN panel_identity_renames r ON k.id=r.key_id AND r.state!='done' WHERE k.server_id=? AND (k.sub_id=? OR k.panel_email COLLATE NOCASE IN(SELECT value FROM json_each(?)) OR r.new_email COLLATE NOCASE IN(SELECT value FROM json_each(?)))",params![sid,sub,emails,emails])?);
            if server["is_active"]!=1 {continue}
            let mut ids=BTreeSet::new();
            for entry in &inbounds {
                if panel::selected(server,entry)? {ids.insert(n(&entry["id"]));}
            }
            scopes.insert(sid,ids);
        }
        if !existing.is_empty(){
            require(existing.iter().all(|k|k["user_id"]==uid),"subscription_owned")?;
            if group==0{group=n(&existing[0]["group_id"]);}
            require(existing.iter().all(|k|k["group_id"]==group),GROUP)?;
            require(existing.len()==list.len() && list.iter().all(|m|existing.iter().any(|k| k["sub_id"]==sub&&(k["panel_email"]==m.record["email"]||k["new_email"]==m.record["email"]))),AMBIGUOUS)?;
        }
        let mut options=vec![];
        for g in rows(&tx,"SELECT g.id,g.name,t.id AS tariff FROM tariff_groups g JOIN tariffs t ON g.id=t.group_id AND t.system_type='admin_custom' WHERE ?=0 OR g.id=? ORDER BY g.id",[group,group])?{
            let allowed=rows(&tx,"SELECT server_id FROM server_groups WHERE group_id=?",[n(&g["id"])])?;
            let selected:Option<Vec<_>>=list.iter().map(|m|scopes.iter().filter(|(sid,ids)|allowed.iter().any(|v|n(&v["server_id"])==**sid)&&m.inbound_ids.is_subset(ids)).min_by_key(|(sid,ids)|(ids.len(),**sid)).map(|(sid,_)|*sid)).collect();
            if let Some(selected)=selected{options.push((g,selected))}
        }
        require(!options.is_empty(),GROUP)?;
        if options.len()>1{
            let groups:Vec<_>=options.iter().map(|(g,_)|json!({"id":g["id"],"name":g["name"]})).collect();
            return Ok(json!({"state":"select_group","key_ids":[],"groups":groups}))
        }
        let (g,selected)=options.pop().unwrap();
        let mut ids:Vec<i64>=existing.iter().map(|k|n(&k["id"])).collect();
        if ids.is_empty(){
            require(list.len()==1 && keys::available(&tx,uid)?,"action_unavailable")?;
            for (m,sid) in list.iter().zip(selected){
                ids.push(insert(&tx,uid,&user,n(&g["tariff"]),sid,m,&endpoint)?);
            }
        }
        ids.sort_unstable();
        tx.commit()?;
        Ok(json!({"state":"completed","key_ids":ids,"groups":[]}))
    }).await?;
    for id in result["key_ids"].as_array().unwrap() {
        if !identity::process(app, n(id)).await? {
            let mut pending = result.clone();
            pending["state"] = json!("pending");
            return Ok(pending);
        }
    }
    Ok(result)
}

#[test]
fn subscription_formats_use_distinct_panel_endpoints() -> Result<()> {
    let server = json!({"host":"2001:db8::1"});
    let mut cfg = json!({"subEnable":true,"subURI":"https://vpn.test/plain/",
        "subJsonEnable":"true","subJsonURI":"https://cdn.test/custom/",
        "subJsonPath":"/private-json/","subPort":"8443","subKeyFile":"key","subCertFile":"cert"});
    assert_eq!(
        Format::Standard.url(&cfg, &server, "abc")?,
        "https://vpn.test/plain/abc"
    );
    assert_eq!(
        Format::Json.url(&cfg, &server, "abc")?,
        "https://cdn.test/custom/abc"
    );
    cfg["subJsonURI"] = json!("");
    assert_eq!(
        Format::Json.url(&cfg, &server, "abc")?,
        "https://[2001:db8::1]:8443/private-json/abc"
    );
    cfg["subDomain"] = json!("sub.test");
    cfg["subPort"] = json!(443);
    assert_eq!(
        Format::Json.url(&cfg, &server, "abc")?,
        "https://sub.test/private-json/abc"
    );
    cfg["subJsonPath"] = Value::Null;
    assert!(Format::Json.url(&cfg, &server, "abc").is_err());
    cfg["subJsonURI"] = json!("https://cdn.test/custom/");
    cfg["subJsonEnable"] = json!(false);
    assert!(Format::Json.url(&cfg, &server, "abc").is_err());
    assert!(Format::Standard.url(&cfg, &server, "abc").is_ok());
    cfg["subEnable"] = json!(false);
    assert!(Format::Standard.url(&cfg, &server, "abc").is_err());
    Ok(())
}
