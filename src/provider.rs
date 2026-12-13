//! Adapter for locally installed payment modules. A webhook only triggers a fresh
//! provider lookup; neither the request body nor a browser can mark an order paid.
use crate::*;
use axum::http::Uri;
use rust_decimal::Decimal;
use subtle::ConstantTimeEq;
const ERR: &str = "payment_method_unavailable";

pub fn register(c: &Connection, list: &modules::Registry) -> Result<()> {
    for (id, m) in list {
        let Some(p) = m.spec.get("payment") else {
            continue;
        };
        let cur = s(&p["currency"]);
        let label = s(&p["label"]);
        require(
            id.len() <= 32
                && !payment::PROVIDERS.iter().any(|(v, _)| v == id)
                && (cur.is_empty()
                    || cur.len() == 3 && cur.bytes().all(|b| b.is_ascii_uppercase()))
                && (1..=64).contains(&label.chars().count()),
            ERR,
        )?;
        c.execute(
            "INSERT INTO temp.rust_providers(id,label,currency,topup) VALUES(?,?,?,?)",
            params![id, label, cur, p["topup"] == true],
        )?;
    }
    Ok(())
}
pub fn methods(c: &Connection, topup: bool) -> Result<Vec<Value>> {
    let mut list = vec![];
    if setting(c, "custom_extensions_enabled")? == "1" {
        for v in rows(
            c,
            "SELECT * FROM temp.rust_providers WHERE ?=0 OR topup=1 ORDER BY id",
            [topup],
        )? {
            let id = s(&v["id"]);
            if modules::active(c, id)? {
                list.push(
                    json!({"id":format!("ext_{id}"),"label":v["label"],"presentation":"link"}),
                );
            }
        }
    }
    Ok(list)
}
pub fn currency(c: &Connection, id: &str, default: &str) -> Result<String> {
    let row = one(
        c,
        "SELECT currency FROM temp.rust_providers WHERE id=?",
        [id],
    )?;
    require(!row.is_null(), ERR)?;
    Ok(if s(&row["currency"]).is_empty() {
        default
    } else {
        s(&row["currency"])
    }
    .to_owned())
}
async fn invoke(app: &App, v: &Value, action: &str) -> Result<Value> {
    let id = s(&v["payment_type"])
        .strip_prefix("ext_")
        .ok_or(Fault(ERR))?;
    let m = modules::get(app, id).await?;
    require(m.spec["payment"].is_object(), ERR)?;
    let order = s(&v["order_id"]);
    let inputs = json!({"order_id":order,"provider_payment_id":v["provider_payment_id"],"amount":v["charge_amount"],
        "currency":v["charge_currency"],"purpose":v["purpose"],"description":v["description"]});
    m.invoke(app, n(&v["user_id"]), "payment", action, inputs, order)
        .await
}

pub async fn create(app: &App, v: &Value) -> Result<(String, String)> {
    let out = invoke(app, v, "create").await?;
    let external = s(&out["provider_payment_id"]);
    let url = url::Url::parse(s(&out["payment_url"])).map_err(|_| Fault(ERR))?;
    require(
        out["order_id"] == v["order_id"]
            && (1..=200).contains(&external.len())
            && url.scheme() == "https"
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none(),
        ERR,
    )?;
    Ok((external.to_owned(), url.into()))
}
fn success(v: &Value, res: &Value) -> Result<bool> {
    require(
        res["order_id"] == v["order_id"]
            && !s(&v["provider_payment_id"]).is_empty()
            && res["provider_payment_id"] == v["provider_payment_id"]
            && res["currency"] == v["charge_currency"]
            && s(&res["amount"]).parse::<Decimal>()?
                == s(&v["charge_amount"]).parse::<Decimal>()?,
        ERR,
    )?;
    match s(&res["status"]) {
        "succeeded" => Ok(true),
        "pending" | "canceled" | "failed" => Ok(false),
        _ => bail!(Fault(ERR)),
    }
}
pub async fn verify(app: &App, v: &Value, cancel: bool) -> Result<bool> {
    let result = invoke(app, v, "check").await?;
    if success(v, &result)? {
        return Ok(true);
    }
    if cancel && result["status"] == "pending" {
        let after = invoke(app, v, "cancel").await?;
        if success(v, &after)? {
            return Ok(true);
        }
        require(after["status"] == "canceled", "order_unavailable")?;
    }
    Ok(false)
}

async fn process(app: App, id: String, h: HeaderMap, uri: Uri, data: Bytes) -> Result<Value> {
    let m = modules::get(&app, &id).await?;
    require(m.spec["payment"]["webhook"] == true, "route_not_found")?;
    let secret = tokio::fs::read(Path::new("custom_extensions").join(&id).join("payment.key"))
        .await
        .map_err(|_| Fault("access_denied"))?;
    let mut supplied = header(&h, "x-yadreno-webhook-secret").to_string();
    if supplied.is_empty() {
        supplied = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
            .find(|(k, _)| k == "secret")
            .map(|(_, v)| v.into_owned())
            .unwrap_or_default();
    }
    require(
        !secret.is_empty() && bool::from(secret.ct_eq(supplied.as_bytes())),
        "access_denied",
    )?;
    let mut headers = json!({});
    if let Some(keys) = m.spec["payment"]["headers"].as_array() {
        for name in keys {
            let name = s(name).to_ascii_lowercase();
            if !matches!(
                name.as_str(),
                "cookie" | "authorization" | "x-yadreno-webhook-secret"
            ) {
                headers[&name] = json!(header(&h, &name));
            }
        }
    }
    let body = std::str::from_utf8(&data).map_err(|_| Fault("invalid_request"))?;
    let payload = json!({"body":body,"headers":headers,"content_type":header(&h,"content-type")});
    let result = m
        .invoke(&app, 0, "payment", "webhook", payload, &digest(&data))
        .await?;
    let order = s(&result["order_id"]).to_string();
    require(!order.is_empty(), "order_unavailable")?;
    let key = order.clone();
    let uid=db::run(&app.db,move|c|{
        require(setting(c,"custom_payment_webhooks_enabled")?=="1","access_denied")?;
        let row=one(c,"SELECT p.user_id FROM payments p JOIN payment_provider_orders r ON r.order_id=p.order_id WHERE p.order_id=? AND p.payment_type=? AND r.provider_payment_id IS NOT NULL AND p.status IN ('pending','paid')",params![key,format!("ext_{id}")])?;
        row["user_id"].as_i64().ok_or_else(||Fault("order_unavailable").into())
    }).await?;
    let v = payment::process(&app, uid, &order, "check").await?;
    Ok(json!({"ok":true,"order_id":order,"status":v["status"]}))
}

async fn handler(
    State(app): State<App>,
    axum::extract::Path(id): axum::extract::Path<String>,
    h: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    match process(app, id, h, uri, body).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => fault(e),
    }
}
pub async fn start(app: App) -> Result<()> {
    let cfg = db::run(&app.db, |c| {
        if setting(c, "custom_payment_webhooks_enabled")? != "1"
            || setting(c, "custom_extensions_enabled")? != "1"
        {
            return Ok(None);
        }
        let prefix = setting(c, "custom_payment_webhooks_path_prefix")?
            .trim_end_matches('/')
            .to_owned();
        require(
            prefix.starts_with('/')
                && !prefix.contains("//")
                && prefix
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/_-".contains(&b)),
            ERR,
        )?;
        let host = setting(c, "custom_payment_webhooks_host")?;
        let port = setting(c, "custom_payment_webhooks_port")?.parse::<u16>()?;
        require(port > 0 && !host.is_empty(), ERR)?;
        Ok(Some((host, port, prefix)))
    })
    .await?;
    if let Some((host, port, prefix)) = cfg {
        let listener = tokio::net::TcpListener::bind((host.as_str(), port)).await?;
        let router = axum::Router::new()
            .route(
                &format!("{prefix}/health"),
                axum::routing::get(|| async { Json(json!({"ok":true})) }),
            )
            .route(&format!("{prefix}/{{id}}"), axum::routing::post(handler))
            .layer(axum::extract::DefaultBodyLimit::max(1024 * 1024))
            .with_state(app);
        tokio::spawn(async move {
            if axum::serve(listener, router).await.is_err() {
                tracing::error!("payment webhook listener stopped")
            }
        });
    }
    Ok(())
}
#[test]
fn verify_custom_provider() -> Result<()> {
    let order = json!({"order_id":"test","provider_payment_id":"p","charge_amount":"120.00","charge_currency":"RUB"});
    let paid = json!({"order_id":"test","provider_payment_id":"p","amount":"120","currency":"RUB","status":"succeeded"});
    assert!(success(&order, &paid)?);
    for field in [
        "order_id",
        "provider_payment_id",
        "amount",
        "currency",
        "status",
    ] {
        let mut bad = paid.clone();
        bad[field] = json!("0");
        assert!(!success(&order, &bad).unwrap_or_default());
    }
    Ok(())
}
