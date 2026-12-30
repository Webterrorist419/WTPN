use crate::*;
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;

const COOKIE: &str = "__Host-yadreno_session";
const CSRF: &str = "__Host-yadreno_csrf";
const TTL: i64 = 604800;
const AUTH: &str = "authentication_failed";
static WAIT: Semaphore = Semaphore::const_new(8);
static WORK: Semaphore = Semaphore::const_new(2);

async fn password(text: &str, encoded: Option<String>) -> Result<String> {
    let verify = encoded.is_some();
    let count = text.chars().count();
    require(
        if verify {
            count <= 128
        } else {
            (12..=128).contains(&count)
        },
        "password_invalid",
    )?;
    let text = text.to_string();
    let wait = WAIT
        .try_acquire()
        .map_err(|_| Fault("authentication_busy"))?;
    let permit = WORK.acquire().await?;
    tokio::task::spawn_blocking(move || {
        let _hold = (wait, permit);
        let a = Argon2::default();
        if let Some(raw) = encoded {
            if raw.is_empty() {
                let _ = a.hash_password(
                    text.as_bytes(),
                    &SaltString::generate(&mut rand::rngs::OsRng),
                );
                bail!(Fault(AUTH))
            }
            let ph = PasswordHash::new(&raw).map_err(|_| Fault(AUTH))?;
            a.verify_password(text.as_bytes(), &ph)
                .map_err(|_| Fault(AUTH))?;
            Ok(String::new())
        } else {
            Ok(a.hash_password(
                text.as_bytes(),
                &SaltString::generate(&mut rand::rngs::OsRng),
            )
            .map_err(|_| Fault("authentication_busy"))?
            .to_string())
        }
    })
    .await?
}
fn cookie<'a>(h: &'a HeaderMap, name: &str) -> &'a str {
    header(h, "cookie")
        .split(';')
        .filter_map(|x| x.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map_or("", |(_, v)| v)
}
fn response(v: Value, cookies: &[(&str, &str, i64)]) -> Response {
    let mut res = Json(v).into_response();
    for (name, value, age) in cookies {
        let extra = if *name == CSRF { "" } else { "; HttpOnly" };
        res.headers_mut().append(
            "set-cookie",
            format!("{name}={value}; Path=/; Max-Age={age}; Secure; SameSite=Lax{extra}")
                .parse()
                .unwrap(),
        );
    }
    res
}
pub fn session(c: &Connection, hash: &str) -> Result<Value> {
    one(
        c,
        "SELECT a.*,u.telegram_id FROM account_sessions a JOIN users u ON a.user_id=u.id LEFT JOIN account_credentials v ON v.user_id=u.id WHERE a.token_hash=? AND a.revoked_at IS NULL AND a.expires_at>unixepoch() AND a.credential_version=coalesce(v.version,0) AND u.is_banned=0 AND u.deletion_pending=0 AND u.merged_into_user_id IS NULL",
        [hash],
    )
}
pub async fn current(app: &App, h: &HeaderMap, post: bool) -> Result<Value> {
    let raw = cookie(h, COOKIE);
    if !(32..=128).contains(&raw.len()) {
        return Ok(Value::Null);
    }
    let hash = digest(raw);
    let u = db::run(&app.db, move |c| {
        let current=session(c,&hash)?;
        if let Some(id)=current["user_id"].as_i64(){
            c.execute("UPDATE users SET last_activity_at=unixepoch() WHERE id=? AND coalesce(last_activity_at,0)<unixepoch()-60",[id])?;
        }
        Ok(current)
    }).await?;
    if post && !u.is_null() {
        require(
            bool::from(
                s(&u["csrf_hash"])
                    .as_bytes()
                    .ct_eq(digest(header(h, "x-csrf-token")).as_bytes()),
            ),
            "csrf_failed",
        )?;
    }
    Ok(u)
}
pub fn issue(
    c: &Connection,
    id: i64,
    version: i64,
    method: &str,
    code: Option<String>,
) -> Result<Response> {
    let u = one(
        c,
        "SELECT telegram_id FROM users u LEFT JOIN account_credentials a ON a.user_id=u.id WHERE u.id=? AND coalesce(a.version,0)=? AND u.deletion_pending=0 AND is_banned=0 AND merged_into_user_id IS NULL",
        [id, version],
    )?;
    require(!u.is_null(), AUTH)?;
    let source = "site";
    let (secret, csrf, expires) = (token(32), token(32), now() + TTL);
    c.execute("INSERT INTO account_sessions(token_hash,csrf_hash,user_id,source,credential_version,created_at,authenticated_at,expires_at,authentication_method) VALUES(?,?,?,?,?,unixepoch(),unixepoch(),?,?)",params![digest(&secret),digest(&csrf),id,source,version,expires,if method=="linked"{"password"}else{method}])?;
    c.execute(
        "UPDATE users SET last_activity_at=unixepoch() WHERE id=?",
        [id],
    )?;
    let mut v = json!({"account_id":id,"telegram_id":u["telegram_id"],"csrf":csrf,"expires_at":expires,"source":source});
    if let Some(code) = code {
        v["recovery_code"] = code.into();
    }
    if method == "linked" {
        v = json!({"account_id":id,"telegram_id":u["telegram_id"],"pending_renames":0,"session":v});
    }
    Ok(response(v, &[(COOKIE, &secret, TTL), (CSRF, &csrf, TTL)]))
}
pub async fn throttle(app: &App, kind: &'static str, h: &HeaderMap, id: &str) -> Result<()> {
    let ip = header(h, "x-real-ip").to_owned();
    let subject = id.to_owned();
    db::run(&app.db, move |c| limit(c, kind, &ip, &subject)).await
}
fn limit(c: &Connection, kind: &str, ip: &str, id: &str) -> Result<()> {
    let (ips, accounts, window) = if kind == "auth/register" {
        (5, 5, 600)
    } else {
        (24, 8, 300)
    };
    for (suffix, cap, seconds) in [
        ("global".into(), 240, 60),
        (format!("ip:{}", digest(ip)), ips, window),
        (
            format!("account:{}", digest(id.to_lowercase())),
            accounts,
            window,
        ),
    ] {
        if suffix.starts_with("account:") && id.is_empty() {
            continue;
        }
        let used:i64=c.query_row("INSERT INTO auth_rate_limits VALUES(?,unixepoch(),1) ON CONFLICT(bucket) DO UPDATE SET count=CASE WHEN window_start+?<=unixepoch() THEN 1 ELSE count+1 END, window_start=CASE WHEN window_start+?<=unixepoch() THEN unixepoch() ELSE window_start END RETURNING count",params![format!("{kind}:{suffix}"),seconds,seconds],|r|r.get(0))?;
        require(used <= cap, "rate_limited")?;
    }
    Ok(())
}
pub fn settings() -> Value {
    json!({"password_recovery_available": true,"recovery_file":true})
}

fn validate_login(s: &str) -> Result<()> {
    require(
        (3..=32).contains(&s.len())
            && s.bytes()
                .all(|x| x.is_ascii_alphanumeric() || x == b'-' || x == b'_'),
        "login_invalid",
    )
}
pub fn recovered(session: &Value) -> bool {
    session["authentication_method"] == "recovery" && n(&session["authenticated_at"]) >= now() - 900
}

fn invalidate(c: &Connection, id: i64) -> Result<()> {
    c.execute(
        "UPDATE account_sessions SET revoked_at=unixepoch() WHERE user_id=? AND revoked_at IS NULL",
        [id],
    )?;
    c.execute(
        "DELETE FROM account_link_requests WHERE user_id=? AND state<>'completed'",
        [id],
    )?;
    Ok(())
}
// A file contains a single random bearer credential. Index only its digest.
// Matching, consuming, replacing and issuing the session share a transaction.
fn recover(c: &mut Connection, key: &str) -> Result<Response> {
    require(
        key.len() == 43
            && key
                .bytes()
                .all(|v| v.is_ascii_alphanumeric() || matches!(v, b'-' | b'_')),
        AUTH,
    )?;
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let replacement = token(32);
    let account = one(
        &tx,
        "UPDATE account_credentials SET recovery_hash=?,version=version+1,updated_at=unixepoch()
        WHERE recovery_hash=? AND login IS NOT NULL RETURNING user_id,version",
        params![digest(&replacement), digest(key)],
    )?;
    let uid = account["user_id"].as_i64().ok_or(Fault(AUTH))?;
    invalidate(&tx, uid)?;
    let r = issue(
        &tx,
        uid,
        n(&account["version"]),
        "recovery",
        Some(replacement),
    )?;
    tx.commit()?;
    Ok(r)
}

pub async fn handle(app: &App, route: &str, h: &HeaderMap, u: Value, b: Value) -> Result<Response> {
    let user = n(&u["user_id"]);
    match route {
        "auth/register" | "auth/login" | "auth/recover" => {}
        "auth/logout" | "account/credentials" | "account/recovery/code" => {
            require(user > 0, "authentication_required")?
        }
        _ => bail!(Fault("route_not_found")),
    }
    if route == "auth/logout" {
        db::run(&app.db, move |c| {
            c.execute(
                "UPDATE account_sessions SET revoked_at=unixepoch() WHERE token_hash=?",
                [s(&u["token_hash"])],
            )?;
            Ok(())
        })
        .await?;
        return Ok(response(
            json!({"logged_out":true}),
            &[(COOKIE, "", 0), (CSRF, "", 0)],
        ));
    }
    let register = route == "auth/register";
    let login = s(&b["login"]).trim().to_ascii_lowercase();
    let identity = if route.starts_with("account/") {
        user.to_string()
    } else {
        login.clone()
    };
    let ip = header(h, "x-real-ip").to_owned();
    let kind = route.to_owned();
    db::run(&app.db, move |c| limit(c, &kind, &ip, &identity)).await?;
    if route == "auth/recover" {
        let key = s(&b["key"]).to_owned();
        return db::run(&app.db, move |c| recover(c, &key)).await;
    }
    let rotate = route == "account/recovery/code";
    if !rotate {
        validate_login(&login)?;
    }
    let pw = s(&b["password"]);
    let lookup = login.clone();
    let signing_in = route == "auth/login";
    let cred = if register {
        Value::Null
    } else {
        db::run(&app.db,move|c|{
            let query="SELECT a.user_id,a.password_hash,a.version FROM account_credentials a JOIN users u ON u.id=a.user_id
                WHERE u.is_banned=0 AND u.deletion_pending=0 AND u.merged_into_user_id IS NULL AND ";
            if signing_in {one(c,&format!("{query} a.login=?"),[lookup])}
            else {one(c,&format!("{query} a.user_id=?"),[user])}
        }).await?
    };
    let ver = n(&cred["version"]);
    let existing = || Some(s(&cred["password_hash"]).to_owned());
    if signing_in {
        password(pw, existing()).await?;
        let id = n(&cred["user_id"]);
        return db::run(&app.db, move |c| issue(c, id, ver, "password", None)).await;
    }
    if !register && !recovered(&u) {
        password(
            if rotate {
                pw
            } else {
                s(&b["current_password"])
            },
            existing(),
        )
        .await?;
    }
    let encoded = if rotate {
        String::new()
    } else {
        password(pw, None).await?
    };
    db::run(&app.db,move|c|{
        let tx=c.transaction()?;
        let id=if register {
            db::user(&tx,&Value::Null,if edition::free(&tx)?{""}else{s(&b["referral_code"])})?
        }else{
            let current=session(&tx,s(&u["token_hash"]))?;
            require(current["user_id"]==user && current["credential_version"]==ver && (!recovered(&u)||recovered(&current)),AUTH)?;
            user
        };
        let code=token(32);
        let r=if rotate {
            require(tx.execute("UPDATE account_credentials SET recovery_hash=?,updated_at=unixepoch() WHERE user_id=? AND version=?",params![digest(&code),id,ver])?==1,AUTH)?;
            response(json!({"recovery_code":code}),&[])
        }else{
            require(one(&tx,"SELECT 1 FROM account_credentials WHERE login=? AND user_id<>?",params![login,id])?.is_null(),if register{"registration_failed"}else{"login_unavailable"})?;
            tx.execute("INSERT INTO account_credentials(user_id,login,password_hash,recovery_hash,terms_accepted_at,updated_at,version)
                VALUES(?,?,?,?,unixepoch(),unixepoch(),?) ON CONFLICT(user_id) DO UPDATE SET
                login=excluded.login,password_hash=excluded.password_hash,recovery_hash=excluded.recovery_hash,
                phone=NULL,phone_verified=0,version=excluded.version,updated_at=unixepoch()",
                params![id,login,encoded,digest(&code),ver+1])?;
            invalidate(&tx,id)?;
            issue(&tx,id,ver+1,"password",Some(code))?
        };
        tx.commit()?;Ok(r)
    }).await
}
