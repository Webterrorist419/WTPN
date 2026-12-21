//! Verified identities, per-installation mail credentials and durable outbox.
use crate::*;
use lettre::{
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
    message::{Mailbox, MultiPart},
    transport::smtp::authentication::Credentials,
};
use rand::Rng;
use ring::{aead, hmac};
use std::time::Duration;
use telegram::{btn, page};
const BAD: &str = "invalid_request";
const FIELDS: &[(&str, &str)] = &[
    ("host", "Сервер"),
    ("port", "Порт"),
    ("tls", "Шифрование · TLS или STARTTLS"),
    ("username", "Логин"),
    ("password", "Пароль приложения"),
    ("from", "Адрес отправителя"),
    ("name", "Имя"),
    ("reply", "Reply-To"),
    ("timeout", "Тайм-аут, секунд"),
    ("rate", "Писем в минуту"),
    ("retries", "Повторов"),
];
const EVENTS: &[(&str, &str)] = &[
    ("otp", "Код входа"),
    ("verify", "Подтверждение почты"),
    ("welcome", "Регистрация"),
    ("changed", "Изменение почты"),
    ("telegram", "Привязка Telegram"),
    ("issued", "Подписка выдана"),
    ("expired", "Срок подписки истёк"),
    ("soon", "Срок подписки заканчивается"),
    ("low", "Трафик заканчивается"),
    ("empty", "Трафик исчерпан"),
    ("recovery", "Восстановление доступа"),
    ("login", "Новый вход"),
    ("security", "Настройки безопасности"),
    ("paid", "Оплата принята"),
    ("failed", "Ошибка оплаты"),
    ("balance", "Баланс пополнен"),
    ("renewed", "Подписка продлена"),
    ("traffic", "Трафик добавлен"),
    ("devices", "Добавлены устройства"),
];
fn commercial(kind: &str) -> bool {
    matches!(
        kind,
        "paid" | "failed" | "balance" | "renewed" | "traffic" | "devices"
    )
}
fn address(v: &str) -> Result<String> {
    let v = v.trim().to_ascii_lowercase();
    require(
        v.len() <= 254 && v.parse::<lettre::Address>().is_ok() && !v.contains(char::is_control),
        "email_invalid",
    )?;
    Ok(v)
}
fn key(cfg: &config::Config) -> Result<Vec<u8>> {
    let p = cfg.database.with_extension("mail-key");
    if !p.exists() {
        let mut raw = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut raw);
        config::private_write(&p, &raw)?;
    }
    let raw = std::fs::read(p)?;
    ensure!(raw.len() == 32, "mail key unavailable");
    Ok(raw)
}
fn crypt(cfg: &config::Config, kind: &str, input: &str, seal: bool) -> Result<String> {
    let k = aead::UnboundKey::new(&aead::AES_256_GCM, &key(cfg)?).map_err(|_| Fault(BAD))?;
    let k = aead::LessSafeKey::new(k);
    let aad = aead::Aad::from(kind.as_bytes());
    if seal {
        let mut iv = [0; 12];
        rand::rngs::OsRng.fill_bytes(&mut iv);
        let mut bytes = input.as_bytes().to_vec();
        k.seal_in_place_append_tag(aead::Nonce::assume_unique_for_key(iv), aad, &mut bytes)
            .map_err(|_| Fault(BAD))?;
        Ok(URL_SAFE_NO_PAD.encode([iv.to_vec(), bytes].concat()))
    } else {
        let mut raw = URL_SAFE_NO_PAD.decode(input)?;
        require(raw.len() >= 28, BAD)?;
        let (iv, data) = raw.split_at_mut(12);
        let plain = k
            .open_in_place(
                aead::Nonce::try_assume_unique_for_key(iv).map_err(|_| Fault(BAD))?,
                aad,
                data,
            )
            .map_err(|_| Fault(BAD))?;
        Ok(String::from_utf8(plain.to_vec())?)
    }
}
pub(super) fn options(c: &Connection, cfg: &config::Config) -> Result<Value> {
    let mut v = json!({"timeout":15,"rate":30,"retries":3,"name":"WTPN","port":465,"tls":"tls","enabled":false});
    if let Some(old) = &cfg.smtp {
        v = json!({"timeout":15,"rate":30,"retries":3,"name":"WTPN","port":old.port,"tls":if old.tls=="implicit"{"tls"}else{"starttls"},"enabled":true,"host":old.host,"username":old.username,"from":old.from});
    }
    let raw = setting(c, "mail_options")?;
    if !raw.is_empty() {
        v = serde_json::from_str(&raw)?;
    }
    Ok(v)
}
pub fn enabled(c: &Connection, cfg: &config::Config) -> Result<bool> {
    let v = options(c, cfg)?;
    Ok(v["enabled"] == true
        && !s(&v["host"]).is_empty()
        && s(&v["from"]).parse::<Mailbox>().is_ok())
}
pub(super) fn transport(
    cfg: &config::Config,
    v: &Value,
) -> Result<AsyncSmtpTransport<Tokio1Executor>> {
    let host = s(&v["host"]);
    let mut b = match s(&v["tls"]) {
        "tls" => AsyncSmtpTransport::<Tokio1Executor>::relay(host)?,
        "starttls" => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(host)?,
        "mock" if host == "127.0.0.1" && std::env::args().any(|a| a == "--offline") => {
            AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host)
        }
        _ => bail!(Fault(BAD)),
    };
    if !s(&v["username"]).is_empty() {
        let pass = if let Some(tag) = v["secret"].as_str() {
            crypt(cfg, "smtp", tag, false)?
        } else {
            cfg.smtp
                .as_ref()
                .filter(|x| x.host == host && x.username == s(&v["username"]))
                .map(|x| x.password.clone())
                .unwrap_or_default()
        };
        b = b.credentials(Credentials::new(s(&v["username"]).to_owned(), pass));
    }
    Ok(b.port(n(&v["port"]) as u16)
        .timeout(Some(Duration::from_secs(n(&v["timeout"]) as u64)))
        .build())
}
pub fn event(c: &Connection, uid: i64, kind: &str) -> Result<()> {
    c.execute("INSERT INTO mail_queue(user_id,kind) SELECT user_id,? FROM contact WHERE user_id=? AND email IS NOT NULL",params![kind,uid])?;
    Ok(())
}
fn proof(cfg: &config::Config, challenge: &str, code: &str) -> Result<String> {
    let k = hmac::Key::new(hmac::HMAC_SHA256, &key(cfg)?);
    Ok(hex::encode(
        hmac::sign(&k, format!("{challenge}:{code}").as_bytes()).as_ref(),
    ))
}
fn request(c: &mut Connection, cfg: &config::Config, email: &str, owner: i64) -> Result<()> {
    let tx = c.transaction()?;
    require(enabled(&tx, cfg)?, "email_unavailable")?;
    let challenge = token(24);
    let code = format!("{:06}", rand::rngs::OsRng.gen_range(0..1_000_000));
    let tag = proof(cfg, &challenge, &code)?;
    let count=tx.execute("INSERT INTO otp VALUES(?,?,?,unixepoch(),0,?) ON CONFLICT(email) DO UPDATE SET digest=excluded.digest,owner=excluded.owner,sent=excluded.sent,attempts=0,challenge=excluded.challenge WHERE otp.sent<=unixepoch()-60",params![email,tag,owner,challenge])?;
    require(count == 1, "rate_limited")?;
    tx.execute(
        "DELETE FROM mail_queue WHERE email=? AND priority=0 AND state='pending'",
        [email],
    )?;
    tx.execute(
        "INSERT INTO mail_queue(email,kind,priority,payload,unique_ref) VALUES(?,?,0,?,?)",
        params![
            email,
            if owner > 0 { "verify" } else { "otp" },
            crypt(cfg, &challenge, &code, true)?,
            challenge
        ],
    )?;
    tx.commit()?;
    Ok(())
}
fn verify(
    c: &mut Connection,
    cfg: &config::Config,
    email: &str,
    b: &Value,
    session: &Value,
    device: &str,
) -> Result<Response> {
    use subtle::ConstantTimeEq;
    let code = s(&b["code"]);
    let referral = s(&b["referral_code"]);
    let source = if b["mini"] == true {
        "mini_app"
    } else {
        "site"
    };
    let owner = n(&session["user_id"]);
    let tx = c.transaction()?;
    require(enabled(&tx, cfg)?, "email_unavailable")?;
    let otp = one(
        &tx,
        "UPDATE otp SET attempts=attempts+1 WHERE email=? AND owner=? AND attempts<5 AND sent>unixepoch()-600 RETURNING *",
        params![email, owner],
    )?;
    let good = !otp.is_null()
        && bool::from(
            proof(cfg, s(&otp["challenge"]), code)?
                .as_bytes()
                .ct_eq(s(&otp["digest"]).as_bytes()),
        );
    if !good {
        tx.commit()?;
        bail!(Fault("invalid_code"))
    }
    tx.execute("DELETE FROM otp WHERE email=?", [email])?;
    let contact = one(&tx, "SELECT user_id FROM contact WHERE email=?", [email])?;
    let legacy = rows(
        &tx,
        "SELECT a.user_id FROM account_credentials a LEFT JOIN contact e ON e.user_id=a.user_id WHERE lower(a.recovery_email)=? AND e.email IS NULL",
        [email],
    )?;
    if contact.is_null()
        && (legacy.len() > 1
            || (owner > 0 && legacy.first().is_some_and(|x| x["user_id"] != owner)))
    {
        tx.commit()?;
        bail!(Fault("link_conflict"))
    }
    let uid = if owner > 0 {
        require(
            auth::session(&tx, s(&session["token_hash"]))?["user_id"] == owner,
            "authentication_required",
        )?;
        if !contact.is_null() && contact["user_id"] != owner {
            tx.commit()?;
            bail!(Fault("link_conflict"))
        }
        let old = one(&tx, "SELECT email FROM contact WHERE user_id=?", [owner])?;
        if let Some(v) = old["email"].as_str().filter(|v| *v != email) {
            tx.execute(
                "INSERT INTO mail_queue(email,kind) VALUES(?,'changed')",
                [v],
            )?;
            tx.execute("UPDATE account_sessions SET revoked_at=unixepoch() WHERE user_id=? AND token_hash<>?",params![owner,s(&session["token_hash"])])?;
        }
        owner
    } else if let Some(id) = contact["user_id"].as_i64() {
        id
    } else {
        if legacy.len() == 1 {
            n(&legacy[0]["user_id"])
        } else {
            db::user(&tx, &Value::Null, if cfg.free() { "" } else { referral })?
        }
    };
    edition::claim_identity(&tx, uid, "email", email)?;
    if contact.is_null() {
        tx.execute("UPDATE account_credentials SET recovery_email=NULL WHERE user_id=? AND lower(recovery_email)<>?",params![uid,email])?;
        tx.execute("DELETE FROM account_email_tokens WHERE user_id=?", [uid])?;
        tx.execute("INSERT INTO contact(user_id,email,verified_at,unsubscribe) VALUES(?,?,unixepoch(),?) ON CONFLICT(user_id) DO UPDATE SET email=excluded.email,verified_at=unixepoch(),unsubscribe=excluded.unsubscribe,news=0,ads=0",params![uid,email,token(32)])?;
        event(&tx, uid, if owner == 0 { "welcome" } else { "changed" })?;
    }
    let result = if owner > 0 {
        Json(json!({"ok":true})).into_response()
    } else {
        let version = n(&one(
            &tx,
            "SELECT version FROM account_credentials WHERE user_id=?",
            [uid],
        )?["version"]);
        auth::issue(&tx, uid, version, source, "email", None, device)?
    };
    tx.commit()?;
    Ok(result)
}
pub async fn endpoint(
    app: &App,
    route: &str,
    h: &HeaderMap,
    u: Value,
    b: Value,
    post: bool,
) -> Result<Response> {
    let uid = n(&u["user_id"]);
    let app2 = app.clone();
    if route.starts_with("auth/otp/") {
        require(
            post && matches!(route, "auth/otp/request" | "auth/otp/verify"),
            BAD,
        )?;
        let email = address(s(&b["email"]))?;
        let device = auth::device(h);
        let send = route.ends_with("/request");
        auth::throttle(
            app,
            if send {
                "auth/otp/request"
            } else {
                "auth/otp/verify"
            },
            h,
            &email,
        )
        .await?;
        return db::run(&app.db, move |c| {
            if send {
                request(c, &app2.cfg, &email, uid)?;
                Ok(Json(json!({"ok":true,"retry_after":60})).into_response())
            } else {
                verify(c, &app2.cfg, &email, &b, &u, &device)
            }
        })
        .await;
    }
    if route == "auth/unsubscribe" {
        require(post && !s(&b["token"]).is_empty(), BAD)?;
        return db::run(&app.db, move |c| {
            let sql = if b["topic"] == "news" {
                "UPDATE contact SET news=0 WHERE unsubscribe=?"
            } else {
                "UPDATE contact SET ads=0 WHERE unsubscribe=?"
            };
            c.execute(sql, [s(&b["token"])])?;
            Ok(Json(json!({"ok":true})).into_response())
        })
        .await;
    }
    require(
        uid > 0 && route == "account/contact",
        "authentication_required",
    )?;
    db::run(&app.db,move|c|{
 let tx=c.transaction()?;
 let hash=s(&u["token_hash"]);
 require(auth::session(&tx,hash)?["user_id"]==uid,"authentication_required")?;
 if post{
 tx.execute("INSERT OR IGNORE INTO contact(user_id) VALUES(?)",[uid])?;
 match s(&b["action"]){
 "all"=>{tx.execute("UPDATE account_sessions SET revoked_at=unixepoch() WHERE user_id=?",[uid])?;},
 "email"=>{require(u["telegram_id"].is_i64(),"last_identity")?;
 tx.execute("UPDATE contact SET email=NULL,verified_at=NULL,unsubscribe=NULL,ads=0,news=0 WHERE user_id=?",[uid])?;
 tx.execute("UPDATE account_credentials SET recovery_email=NULL WHERE user_id=?",[uid])?;
 tx.execute("DELETE FROM account_email_tokens WHERE user_id=?",[uid])?;
 tx.execute("UPDATE account_sessions SET revoked_at=unixepoch() WHERE user_id=?",[uid])?;},
 "telegram"=>{require(!one(&tx,"SELECT 1 FROM contact WHERE user_id=? AND email IS NOT NULL",[uid])?.is_null(),"last_identity")?;
 tx.execute("UPDATE users SET telegram_id=NULL,username=NULL,first_name=NULL,last_name=NULL WHERE id=?",[uid])?;
 tx.execute("UPDATE account_sessions SET revoked_at=unixepoch() WHERE user_id=?",[uid])?;
 tx.execute("DELETE FROM account_link_requests WHERE user_id=?",[uid])?;},
 "preferences"=>{for f in ["mail","telegram","news","ads","subscription"]{if let Some(value)=b[f].as_bool(){tx.execute(&format!("UPDATE contact SET {f}=? WHERE user_id=?"),params![value,uid])?;}}
 if let Some(lang)=b["language"].as_str(){db::seed(lang,false)?;tx.execute("UPDATE contact SET language=? WHERE user_id=?",params![lang,uid])?;}},
 _=>bail!(Fault(BAD))
 }
 }
 let mut out=one(&tx,"SELECT u.id,u.telegram_id,u.created_at,e.email,e.verified_at,coalesce(nullif(e.language,''),?) language,coalesce(e.mail,1) mail,coalesce(e.telegram,1) telegram,coalesce(e.subscription,1) subscription,coalesce(e.news,0) news,coalesce(e.ads,0) ads FROM users u LEFT JOIN contact e ON u.id=e.user_id WHERE u.id=?",params![app2.lang,uid])?;
 out["sessions"]=json!(rows(&tx,"SELECT source,authentication_method,created_at,expires_at,token_hash=? AS current FROM account_sessions WHERE user_id=? AND revoked_at IS NULL AND expires_at>unixepoch() ORDER BY created_at DESC",params![hash,uid])?);
 tx.commit()?;Ok(Json(out).into_response())
 }).await
}

fn stored(c: &Connection, k: &str) -> Result<Value> {
    Ok(serde_json::from_str(&setting(c, k)?).unwrap_or_else(|_| json!({})))
}
fn localized(lang: &str, kind: &str) -> String {
    let strings = match lang {
        "ru" => ["Код подтверждения", "Личный кабинет", "Отписаться"],
        "fr" => ["Code de vérification", "Mon compte", "Se désabonner"],
        "de" => ["Bestätigungscode", "Mein Konto", "Abmelden"],
        "es" => [
            "Código de verificación",
            "Mi cuenta",
            "Cancelar suscripción",
        ],
        "pt" => ["Código de verificação", "Minha conta", "Cancelar inscrição"],
        "tr" => ["Doğrulama kodu", "Hesabım", "Abonelikten çık"],
        "sk" => ["Overovací kód", "Môj účet", "Odhlásiť"],
        "vi" => ["Mã xác minh", "Tài khoản", "Hủy đăng ký"],
        "ar" => ["رمز التحقق", "حسابي", "إلغاء الاشتراك"],
        "fa" => ["کد تأیید", "حساب من", "لغو اشتراک"],
        "id" => ["Kode verifikasi", "Akun saya", "Berhenti berlangganan"],
        "ja" => ["確認コード", "アカウント", "配信停止"],
        "zh-CN" => ["验证码", "我的账户", "取消订阅"],
        "zh-TW" => ["驗證碼", "我的帳戶", "取消訂閱"],
        _ => ["Verification code", "My account", "Unsubscribe"],
    };
    match kind {
        "link" => strings[1].into(),
        "unsubscribe" => strings[2].into(),
        "otp" | "verify" => strings[0].into(),
        _ => {
            let Some(index) = EVENTS.iter().position(|x| x.0 == kind) else {
                return "WTPN".into();
            };
            if lang == "ru" {
                return EVENTS[index].1.into();
            }
            let titles = match lang {
                "de" => [
                    "Willkommen",
                    "E-Mail geändert",
                    "Telegram verknüpft",
                    "Abonnement bereit",
                    "Abonnement abgelaufen",
                    "Abonnement läuft bald ab",
                    "Datenvolumen fast verbraucht",
                    "Datenvolumen verbraucht",
                    "Zugang wiederhergestellt",
                    "Neue Anmeldung",
                    "Sicherheitseinstellungen geändert",
                    "Zahlung erhalten",
                    "Zahlung fehlgeschlagen",
                    "Guthaben aufgeladen",
                    "Abonnement verlängert",
                    "Datenvolumen hinzugefügt",
                    "Geräte hinzugefügt",
                ],
                "fr" => [
                    "Bienvenue",
                    "Adresse e-mail modifiée",
                    "Telegram associé",
                    "Abonnement prêt",
                    "Abonnement expiré",
                    "Fin prochaine de l’abonnement",
                    "Données presque épuisées",
                    "Données épuisées",
                    "Accès rétabli",
                    "Nouvelle connexion",
                    "Paramètres de sécurité modifiés",
                    "Paiement accepté",
                    "Échec du paiement",
                    "Solde crédité",
                    "Abonnement renouvelé",
                    "Données ajoutées",
                    "Appareils ajoutés",
                ],
                "es" => [
                    "Bienvenido",
                    "Correo modificado",
                    "Telegram vinculado",
                    "Suscripción lista",
                    "Suscripción caducada",
                    "Tu suscripción caduca pronto",
                    "Quedan pocos datos",
                    "Datos agotados",
                    "Acceso recuperado",
                    "Nuevo inicio de sesión",
                    "Seguridad actualizada",
                    "Pago aceptado",
                    "Pago fallido",
                    "Saldo recargado",
                    "Suscripción renovada",
                    "Datos añadidos",
                    "Dispositivos añadidos",
                ],
                "pt" => [
                    "Boas-vindas",
                    "E-mail alterado",
                    "Telegram vinculado",
                    "Assinatura pronta",
                    "Assinatura expirada",
                    "A assinatura expira em breve",
                    "Poucos dados restantes",
                    "Dados esgotados",
                    "Acesso restaurado",
                    "Novo acesso",
                    "Segurança atualizada",
                    "Pagamento aceito",
                    "Falha no pagamento",
                    "Saldo creditado",
                    "Assinatura renovada",
                    "Dados adicionados",
                    "Dispositivos adicionados",
                ],
                "sk" => [
                    "Vitajte",
                    "E-mail zmenený",
                    "Telegram prepojený",
                    "Predplatné je pripravené",
                    "Predplatné vypršalo",
                    "Predplatné čoskoro vyprší",
                    "Zostáva málo dát",
                    "Dáta vyčerpané",
                    "Prístup obnovený",
                    "Nové prihlásenie",
                    "Zmena zabezpečenia",
                    "Platba prijatá",
                    "Platba zlyhala",
                    "Kredit doplnený",
                    "Predplatné predĺžené",
                    "Dáta pridané",
                    "Zariadenia pridané",
                ],
                "tr" => [
                    "Hoş geldiniz",
                    "E-posta değiştirildi",
                    "Telegram bağlandı",
                    "Abonelik hazır",
                    "Abonelik sona erdi",
                    "Abonelik yakında sona erecek",
                    "Kalan veri azaldı",
                    "Veri tükendi",
                    "Erişim geri yüklendi",
                    "Yeni oturum",
                    "Güvenlik ayarları değiştirildi",
                    "Ödeme alındı",
                    "Ödeme başarısız",
                    "Bakiye yüklendi",
                    "Abonelik yenilendi",
                    "Veri eklendi",
                    "Cihazlar eklendi",
                ],
                "vi" => [
                    "Chào mừng",
                    "Đã đổi email",
                    "Đã liên kết Telegram",
                    "Gói dịch vụ đã sẵn sàng",
                    "Gói đã hết hạn",
                    "Gói sắp hết hạn",
                    "Sắp hết lưu lượng",
                    "Đã hết lưu lượng",
                    "Đã khôi phục quyền truy cập",
                    "Đăng nhập mới",
                    "Đã đổi cài đặt bảo mật",
                    "Đã nhận thanh toán",
                    "Thanh toán thất bại",
                    "Đã nạp tiền",
                    "Đã gia hạn",
                    "Đã thêm lưu lượng",
                    "Đã thêm thiết bị",
                ],
                "id" => [
                    "Selamat datang",
                    "Email diubah",
                    "Telegram ditautkan",
                    "Langganan siap",
                    "Langganan berakhir",
                    "Langganan segera berakhir",
                    "Kuota hampir habis",
                    "Kuota habis",
                    "Akses dipulihkan",
                    "Login baru",
                    "Pengaturan keamanan diubah",
                    "Pembayaran diterima",
                    "Pembayaran gagal",
                    "Saldo ditambahkan",
                    "Langganan diperpanjang",
                    "Kuota ditambahkan",
                    "Perangkat ditambahkan",
                ],
                "ja" => [
                    "ようこそ",
                    "メールアドレスを変更しました",
                    "Telegramを連携しました",
                    "利用開始のお知らせ",
                    "有効期限が切れました",
                    "まもなく有効期限が切れます",
                    "通信量が残りわずかです",
                    "通信量を使い切りました",
                    "アクセスを復旧しました",
                    "新しいログイン",
                    "セキュリティ設定を変更しました",
                    "お支払いを受け付けました",
                    "お支払いに失敗しました",
                    "残高を追加しました",
                    "契約を更新しました",
                    "通信量を追加しました",
                    "端末を追加しました",
                ],
                "zh-CN" => [
                    "欢迎注册",
                    "邮箱已更改",
                    "已关联 Telegram",
                    "订阅已开通",
                    "订阅已过期",
                    "订阅即将到期",
                    "流量即将用完",
                    "流量已用完",
                    "已恢复访问权限",
                    "新的登录",
                    "安全设置已更改",
                    "付款成功",
                    "付款失败",
                    "余额已充值",
                    "订阅已续期",
                    "已添加流量",
                    "已添加设备",
                ],
                "zh-TW" => [
                    "歡迎註冊",
                    "電子信箱已變更",
                    "已連結 Telegram",
                    "訂閱已啟用",
                    "訂閱已到期",
                    "訂閱即將到期",
                    "流量即將用完",
                    "流量已用完",
                    "已恢復存取權",
                    "新的登入",
                    "安全設定已變更",
                    "付款成功",
                    "付款失敗",
                    "餘額已儲值",
                    "訂閱已續期",
                    "已新增流量",
                    "已新增裝置",
                ],
                "ar" => [
                    "مرحبًا بك",
                    "تم تغيير البريد الإلكتروني",
                    "تم ربط تيليجرام",
                    "الاشتراك جاهز",
                    "انتهى الاشتراك",
                    "سينتهي الاشتراك قريبًا",
                    "البيانات توشك على النفاد",
                    "نفدت البيانات",
                    "تمت استعادة الوصول",
                    "تسجيل دخول جديد",
                    "تغيرت إعدادات الأمان",
                    "تم قبول الدفع",
                    "فشل الدفع",
                    "تم شحن الرصيد",
                    "تم تجديد الاشتراك",
                    "تمت إضافة بيانات",
                    "تمت إضافة أجهزة",
                ],
                "fa" => [
                    "خوش آمدید",
                    "ایمیل تغییر کرد",
                    "تلگرام متصل شد",
                    "اشتراک آماده است",
                    "اشتراک منقضی شد",
                    "اشتراک به زودی منقضی می‌شود",
                    "حجم رو به پایان است",
                    "حجم تمام شد",
                    "دسترسی بازیابی شد",
                    "ورود جدید",
                    "تنظیمات امنیتی تغییر کرد",
                    "پرداخت پذیرفته شد",
                    "پرداخت ناموفق",
                    "موجودی افزایش یافت",
                    "اشتراک تمدید شد",
                    "حجم اضافه شد",
                    "دستگاه اضافه شد",
                ],
                _ => [
                    "Welcome",
                    "Email changed",
                    "Telegram linked",
                    "Subscription ready",
                    "Subscription expired",
                    "Subscription expires soon",
                    "Traffic running low",
                    "Traffic exhausted",
                    "Access restored",
                    "New sign-in",
                    "Security settings changed",
                    "Payment accepted",
                    "Payment failed",
                    "Balance credited",
                    "Subscription renewed",
                    "Extra traffic added",
                    "Extra devices added",
                ],
            };
            titles[index - 2].into()
        }
    }
}
const PARTS: [(&str, &str); 9] = [
    ("subject", "Тема"),
    ("title", "Заголовок"),
    ("body", "Текст"),
    ("signature", "Подпись"),
    ("button", "Текст кнопки"),
    ("url", "Ссылка кнопки"),
    ("image", "Изображение HTTPS"),
    ("format", "Формат text / html"),
    ("links", "Кнопки · название | HTTPS по одной в строке"),
];
fn template(c: &Connection, kind: &str, lang: &str) -> Result<Value> {
    let title = localized(lang, kind);
    let mut v = json!({"subject":format!("WTPN · {title}"),"title":title,"body":if matches!(kind,"otp"|"verify"){"%verification_code%"}else if commercial(kind){"%amount% %currency%"}else{match kind{
 "low"|"empty"=>"%subscription_name% · %traffic_used% / %traffic_limit%",
 "soon"|"issued"|"expired"=>"%subscription_name% · %expire_date%",
 _=>"%email%"
 }},"signature":"WTPN","button":localized(lang,"link"),"url":"%website_url%","format":"text"});
    let custom = stored(c, &format!("mail_tpl_{kind}_{lang}"))?;
    for (k, _) in PARTS {
        if custom[k].is_string() {
            v[k] = custom[k].clone();
        }
    }
    Ok(v)
}
fn render(app: &App, c: &Connection, job: &Value, u: &Value, mut tpl: Value) -> Result<Value> {
    let kind = s(&job["kind"]);
    let addr = s(&job["recipient"]);
    let challenge = s(&job["unique_ref"]);
    let code = if job["priority"] == 0 {
        crypt(&app.cfg, challenge, s(&job["payload"]), false)?
    } else {
        String::new()
    };
    let details: Value = serde_json::from_str(s(&job["payload"])).unwrap_or_default();
    let sub = one(
        c,
        "SELECT k.*,s.name server,CAST(julianday(k.expires_at)-julianday('now') AS INT) days FROM vpn_keys k LEFT JOIN servers s ON s.id=k.server_id WHERE k.user_id=?1 AND (?2=0 OR k.id=?2) ORDER BY k.id DESC LIMIT 1",
        [n(&job["user_id"]), n(&details["key"])],
    )?;
    let payment = if details["amount"].is_i64() {
        json!({"payable_amount_minor":details["amount"],"base_currency":details["currency"]})
    } else if commercial(kind) {
        one(
            c,
            "SELECT payable_amount_minor,base_currency FROM payments WHERE id=json_extract(?,'$.payment')",
            [s(&job["payload"])],
        )?
    } else {
        Value::Null
    };
    let currency = s(&payment["base_currency"]);
    let gb = |v: i64| format!("{:.2} GB", v as f64 / 1073741824.);
    let used = n(&sub["traffic_used"]);
    let cap = n(&sub["traffic_limit"]);
    let support = format!("{}/#help", app.origin);
    let vars = [
        ("username", s(&u["username"]).to_owned()),
        ("email", addr.to_owned()),
        (
            "service_name",
            if app.cfg.free() {
                "FREE WTPN".into()
            } else {
                "WTPN".into()
            },
        ),
        ("subscription_name", s(&sub["custom_name"]).into()),
        ("server", s(&sub["server"]).into()),
        ("traffic_used", gb(used)),
        ("traffic_limit", if cap == 0 { "∞".into() } else { gb(cap) }),
        (
            "traffic_remaining",
            if cap == 0 {
                "∞".into()
            } else {
                gb((cap - used).max(0))
            },
        ),
        (
            "expire_date",
            sub["expires_at"].as_str().unwrap_or("∞").into(),
        ),
        ("days_remaining", n(&sub["days"]).to_string()),
        ("verification_code", code.clone()),
        ("website_url", app.origin.clone()),
        ("support_url", support),
        (
            "amount",
            if commercial(kind) {
                payment::amount(n(&payment["payable_amount_minor"]), currency)
            } else {
                String::new()
            },
        ),
        ("currency", currency.to_string()),
    ];
    for (k, _) in PARTS {
        let mut value = s(&tpl[k]).to_string();
        for (key, val) in &vars {
            let escaped = if k == "body" && tpl["format"] == "html" {
                html(val)
            } else {
                val.clone()
            };
            value = value.replace(&format!("%{key}%"), &escaped);
        }
        tpl[k] = json!(value);
    }
    if !code.is_empty() && !s(&tpl["body"]).contains(&code) {
        tpl["body"] = json!(format!("{}\n{code}", s(&tpl["body"])));
    }
    Ok(tpl)
}
fn links(v: &Value) -> Vec<(String, String)> {
    let mut all = vec![(s(&v["button"]).to_owned(), s(&v["url"]).to_owned())];
    for line in s(&v["links"]).lines() {
        if let Some((a, b)) = line.split_once('|') {
            all.push((a.trim().to_owned(), b.trim().to_owned()));
        }
    }
    all.retain(|(title, url)| !title.is_empty() && edition::valid(url));
    all
}
fn letter(cfg: &Value, to: &str, v: &Value) -> Result<Message> {
    let mut sender = s(&cfg["from"]).parse::<Mailbox>()?;
    if !s(&cfg["name"]).is_empty() {
        sender.name = Some(s(&cfg["name"]).into())
    }
    let mut builder = Message::builder()
        .from(sender)
        .to(to.parse()?)
        .subject(s(&v["subject"]));
    if !s(&cfg["reply"]).is_empty() {
        builder = builder.reply_to(s(&cfg["reply"]).parse()?);
    }
    let strip = regex::Regex::new("<[^>]+>")?;
    let body = s(&v["body"]);
    let mut plain = format!(
        "{}\n{}\n{}",
        s(&v["title"]),
        strip.replace_all(body, " "),
        s(&v["signature"])
    );
    let content = if v["format"] == "html" {
        body.to_owned()
    } else {
        html(body).replace('\n', "<br>")
    };
    let image = if edition::valid(s(&v["image"])) {
        format!(
            "<img style=\"max-width:100%\" src=\"{}\" alt=\"\">",
            html(s(&v["image"])).replace('"', "&quot;")
        )
    } else {
        String::new()
    };
    let mut rich = format!(
        "<html><head><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"></head><body style=\"background:#090909;color:#f6f6f6;font:16px Arial;padding:16px\"><div style=\"max-width:540px;margin:auto;background:#1a1a1a;padding:24px;border-radius:16px\"><b style=\"color:#e5bf49;letter-spacing:3px\">WTPN</b>{image}<h2>{}</h2><p>{content}</p><p>{}</p>",
        html(s(&v["title"])),
        html(s(&v["signature"]))
    );
    for (name, url) in links(v) {
        plain.push_str(&format!("\n{name} · {url}"));
        rich.push_str(&format!("<p><a style=\"display:inline-block;background:#e5bf49;color:#101010;padding:12px;border-radius:8px\" href=\"{}\">{}</a></p>",html(&url).replace('"',"&quot;"),html(&name)));
    }
    rich.push_str("</div></body></html>");
    Ok(builder.multipart(MultiPart::alternative_plain_html(plain, rich))?)
}
fn due(c: &Connection) -> Result<()> {
    c.execute("UPDATE mail_runs SET state='completed' WHERE state='running' AND NOT EXISTS(SELECT 1 FROM mail_queue WHERE campaign=mail_runs.id AND state IN ('pending','sending'))",[])?;
    c.execute("DELETE FROM otp WHERE sent<=unixepoch()-600", [])?;
    c.execute(
        "DELETE FROM mail_queue WHERE priority=0 AND created<=unixepoch()-600",
        [],
    )?;
    let days = setting(c, "notification_days")?.parse::<i64>().unwrap_or(3);
    c.execute("INSERT OR IGNORE INTO mail_queue(user_id,kind,payload,unique_ref)
 SELECT k.user_id,CASE WHEN datetime(expires_at)<=CURRENT_TIMESTAMP THEN 'expired' ELSE 'soon' END,json_object('key',k.id),'expiry:'||k.id||':'||expires_at||':'||(datetime(expires_at)<=CURRENT_TIMESTAMP)
 FROM vpn_keys k JOIN contact e ON e.user_id=k.user_id WHERE e.email IS NOT NULL AND e.subscription=1 AND expires_at IS NOT NULL AND datetime(expires_at)<=datetime('now','+'||?||' days') AND datetime(expires_at)>datetime('now','-1 day')",[days])?;
    c.execute("INSERT OR IGNORE INTO mail_queue(user_id,kind,payload,unique_ref)
 SELECT k.user_id,CASE WHEN traffic_used>=traffic_limit THEN 'empty' ELSE 'low' END,json_object('key',k.id),'usage:'||k.id||':'||date('now')||':'||(traffic_used>=traffic_limit)
 FROM vpn_keys k JOIN contact e ON e.user_id=k.user_id WHERE e.email IS NOT NULL AND e.subscription=1 AND traffic_limit>0 AND traffic_used>=traffic_limit*0.9",[])?;
    Ok(())
}
fn claim(c: &mut Connection, app: &App) -> Result<Option<(Value, Value, Value)>> {
    let tx = c.transaction()?;
    let cfg = options(&tx, &app.cfg)?;
    let active = enabled(&tx, &app.cfg)?;
    let mut job = one(
        &tx,
        "SELECT q.*,r.material,r.topic FROM mail_queue q LEFT JOIN mail_runs r ON r.id=q.campaign WHERE q.state='pending' AND (?1 OR (q.kind='test' AND q.unique_ref LIKE 'test:%')) AND q.due<=unixepoch() AND (q.campaign IS NULL OR (r.state='running' AND r.starts<=unixepoch())) ORDER BY q.priority,q.id LIMIT 1",
        [active],
    )?;
    if job.is_null() {
        return Ok(None);
    }
    let id = n(&job["id"]);
    let uid = n(&job["user_id"]);
    let u = one(
        &tx,
        "SELECT e.*,u.username,u.telegram_id,u.is_banned,u.is_bot_blocked FROM contact e JOIN users u ON e.user_id=u.id WHERE e.user_id=? AND u.merged_into_user_id IS NULL AND u.deletion_pending=0",
        [uid],
    )?;
    let kind = s(&job["kind"]).to_string();
    let tg = job["channel"] == "telegram";
    let address = job["email"].as_str().unwrap_or(s(&u["email"])).to_owned();
    let bulk = kind == "campaign";
    let critical = matches!(
        kind.as_str(),
        "otp" | "verify" | "security" | "changed" | "login" | "recovery" | "telegram"
    );
    let expired = job["priority"] == 0
        && one(
            &tx,
            "SELECT 1 FROM otp WHERE challenge=? AND attempts<5 AND sent>unixepoch()-600",
            [s(&job["unique_ref"])],
        )?
        .is_null();
    let skip = expired
        || (!tg && address.is_empty())
        || (app.cfg.free() && commercial(&kind))
        || setting(&tx, &format!("disable_{kind}"))? == "1"
        || (bulk
            && (u[s(&job["topic"])] != 1
                || u["is_banned"] == 1
                || u["email"] != job["email"]
                || tg
                    && (u["telegram"] != 1
                        || u["is_bot_blocked"] == 1
                        || u["telegram_id"].is_null())))
        || (!tg && !critical && uid > 0 && (u["mail"] != 1 || !bulk && u["subscription"] != 1));
    if skip {
        tx.execute(
            "UPDATE mail_queue SET state='skipped',payload='{}' WHERE id=?",
            [id],
        )?;
        tx.commit()?;
        return Ok(None);
    }
    job["recipient"] = json!(address);
    job["tg"] = u["telegram_id"].clone();
    let lang = u["language"]
        .as_str()
        .filter(|x| !x.is_empty())
        .unwrap_or(&app.lang);
    let mut tpl = if bulk || kind == "test" {
        serde_json::from_str(if bulk {
            s(&job["material"])
        } else {
            s(&job["payload"])
        })?
    } else {
        template(&tx, &kind, lang)?
    };
    if bulk && !tg {
        let lang = tpl["language"]
            .as_str()
            .filter(|x| !x.is_empty())
            .unwrap_or(lang);
        tpl["links"] = json!(format!(
            "{}\n{} | {}/#unsubscribe/{}/{}",
            s(&tpl["links"]),
            localized(lang, "unsubscribe"),
            app.origin,
            s(&job["topic"]),
            s(&u["unsubscribe"])
        ));
    }
    let view = match render(app, &tx, &job, &u, tpl) {
        Ok(view) => view,
        Err(_) => {
            tx.execute(
                "UPDATE mail_queue SET state='failed',payload='{}' WHERE id=?",
                [id],
            )?;
            tx.commit()?;
            return Ok(None);
        }
    };
    tx.execute(
        "UPDATE mail_queue SET state='sending',attempts=attempts+1 WHERE id=?",
        [id],
    )?;
    tx.commit()?;
    Ok(Some((cfg, job, view)))
}
async fn deliver(app: &App, cfg: &Value, job: &Value, tpl: &Value) -> Result<&'static str> {
    if job["channel"] == "telegram" {
        let buttons = links(tpl)
            .into_iter()
            .map(|(name, url)| vec![json!({"text":name,"url":url})])
            .collect::<Vec<_>>();
        let text = format!(
            "{}\n{}",
            s(&tpl["subject"]),
            regex::Regex::new("<[^>]+>")?.replace_all(s(&tpl["body"]), " ")
        );
        let mut msg =
            json!({"chat_id":job["tg"],"text":text,"reply_markup":{"inline_keyboard":buttons}});
        let method = if edition::valid(s(&tpl["image"])) {
            msg["photo"] = tpl["image"].clone();
            msg["caption"] = msg["text"].take();
            "sendPhoto"
        } else {
            "sendMessage"
        };
        telegram::call(app, method, msg).await?;
        return Ok("accepted");
    }
    let msg = letter(cfg, s(&job["recipient"]), tpl)?;
    Ok(match transport(&app.cfg, cfg)?.send(msg).await {
        Ok(_) => "accepted",
        Err(e) if job["kind"] == "test" => return Err(e.into()),
        Err(e) if e.is_transient() || e.is_timeout() => "pending",
        Err(_) => "failed",
    })
}
fn test_result(job: &Value, tpl: &Value, delivery: &Result<&str>) -> Value {
    let addr = html(s(&job["recipient"]));
    let mut kb = vec![];
    let message = if matches!(delivery, Ok("accepted")) {
        format!(
            "✅ Почтовый сервер принял тестовое письмо для <b>{addr}</b>.\nПроверьте «Входящие» и «Спам»."
        )
    } else {
        let error = delivery
            .as_ref()
            .err()
            .and_then(|e| e.downcast_ref::<lettre::transport::smtp::Error>());
        let reason = match error
            .and_then(|e| e.status())
            .map(|code| code.to_string())
            .as_deref()
        {
            Some("535" | "534" | "530") => "Проверьте логин и пароль приложения.",
            Some("550" | "551" | "553" | "554") => {
                "Сервер отклонил письмо. Проверьте адрес получателя и разрешённый адрес отправителя."
            }
            _ if error.is_some_and(|e| e.is_timeout()) => {
                "Сервер не ответил вовремя. Проверьте порт и доступ к SMTP."
            }
            _ if error.is_some_and(|e| e.is_transient()) => {
                "Временный отказ SMTP. Попробуйте позже."
            }
            _ => "Проверьте сервер, порт, шифрование и пароль приложения в настройках SMTP.",
        };
        kb.push(button("⚙️ Настроить SMTP", "config"));
        format!("❌ Отправка на <b>{addr}</b> не подтверждена.\n{reason}")
    };
    kb.push(button(
        if tpl["draft_test"] == true {
            "⬅️ К письму"
        } else {
            "⬅️ К почте"
        },
        if tpl["draft_test"] == true {
            "draft"
        } else {
            "campaigns"
        },
    ));
    page(&message, kb)
}
pub async fn worker(app: App) {
    // An interrupted SMTP DATA acknowledgement is ambiguous. Never replay it blindly.
    let _ = db::run(&app.db, |c| {
        c.execute(
            "UPDATE mail_queue SET state='unknown',payload='{}' WHERE state='sending'",
            [],
        )?;
        Ok(())
    })
    .await;
    let mut next = 0;
    loop {
        if now() >= next {
            let _ = db::run(&app.db, |c| due(c)).await;
            next = now() + 60;
        }
        let state = app.clone();
        if let Ok(Some((cfg, job, tpl))) = db::run(&app.db, move |c| claim(c, &state)).await {
            let delivery = deliver(&app, &cfg, &job, &tpl).await;
            if job["kind"] == "test" {
                let chat = n(&tpl["test_admin"]);
                if chat > 0
                    && app.admins().contains(&chat)
                    && (!std::env::args().any(|a| a == "--offline")
                        || app
                            .cfg
                            .telegram_api
                            .iter()
                            .all(|url| url.starts_with("http://127.0.0.1:")))
                {
                    let view = test_result(&job, &tpl, &delivery);
                    let sender = app.clone();
                    tokio::spawn(async move {
                        let _ = telegram::deliver(&sender, chat, 0, view).await;
                    });
                }
            }
            let mut status = delivery.unwrap_or("failed");
            if status == "pending" && n(&job["attempts"]) >= n(&cfg["retries"]) {
                status = "failed"
            }
            let id = n(&job["id"]);
            let _=db::run(&app.db,move|c|{
 c.execute("UPDATE mail_queue SET state=?1,payload=CASE WHEN ?1='pending' THEN payload ELSE '{}' END,due=unixepoch()+min(300,attempts*30) WHERE id=?2",params![status,id])?;
 Ok(())}).await;
            tokio::time::sleep(Duration::from_millis(
                60000 / n(&cfg["rate"]).clamp(1, 600) as u64,
            ))
            .await;
        } else {
            tokio::time::sleep(Duration::from_millis(350)).await;
        }
    }
}

fn field(v: &mut Value, k: &str, input: &str, cfg: &config::Config) -> Result<()> {
    require(
        !input.is_empty() && !input.contains(['\n', '\r']) && input.len() < 512,
        BAD,
    )?;
    let raw = if input == "-" { "" } else { input };
    if matches!(k, "host" | "username") && s(&v[k]) != raw {
        v["secret"] = Value::Null;
    }
    v[k] = match k {
        "port" | "timeout" | "rate" | "retries" => {
            let (lo, hi) = match k {
                "port" => (1, 65535),
                "timeout" => (1, 120),
                "rate" => (1, 600),
                _ => (0, 10),
            };
            let i = raw.parse::<i64>().map_err(|_| Fault(BAD))?;
            require((lo..=hi).contains(&i), BAD)?;
            json!(i)
        }
        "tls" => {
            let t = raw.to_ascii_lowercase();
            require(matches!(t.as_str(), "tls" | "starttls"), BAD)?;
            json!(t)
        }
        "from" | "reply" if !raw.is_empty() => json!(address(raw)?),
        "host" => {
            require(url::Host::parse(raw).is_ok(), BAD)?;
            json!(raw)
        }
        "password" => {
            v["secret"] = json!(crypt(cfg, "smtp", raw, true)?);
            return Ok(());
        }
        "name" | "username" | "reply" => json!(raw),
        _ => bail!(Fault(BAD)),
    };
    Ok(())
}
pub async fn setup(c: &mut Connection, cfg: &config::Config) -> Result<()> {
    let mut v = options(c, cfg)?;
    for (k, _) in FIELDS {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        field(&mut v, k, line.trim_end_matches(['\n', '\r']), cfg)?;
    }
    let mut test = String::new();
    std::io::stdin().read_line(&mut test)?;
    ensure!(
        transport(cfg, &v)?
            .test_connection()
            .await
            .map_err(|_| anyhow!("SMTP unavailable"))?,
        "SMTP unavailable"
    );
    if !test.trim().is_empty() {
        let msg = letter(
            &v,
            &address(test.trim())?,
            &json!({"subject":"WTPN","title":"SMTP OK"}),
        )?;
        transport(cfg, &v)?
            .send(msg)
            .await
            .map_err(|_| anyhow!("test rejected"))?;
    }
    v["enabled"] = json!(true);
    set(c, "mail_options", &v.to_string())
}
const AUD: &[(&str, &str)] = &[
    ("all", "Все"),
    ("active", "Активна"),
    ("none", "Нет подписки"),
    ("expired", "Истекла"),
    ("soon", "Истекает"),
    ("empty", "Трафик исчерпан"),
    ("server", "ID сервера"),
    ("tariff", "ID тарифа"),
    ("lang", "Язык"),
    ("dates", "Даты регистрации"),
    ("user", "ID пользователя"),
    ("paid", "Платили"),
    ("unpaid", "Не платили"),
    ("trial", "Пробная"),
];
fn audience(c: &Connection, v: &Value) -> Result<Vec<Value>> {
    let a = s(&v["audience"]);
    let key = match a {
        "active" => {
            "k.id IS NOT NULL AND (k.expires_at IS NULL OR k.expires_at>CURRENT_TIMESTAMP) AND (k.traffic_limit=0 OR k.traffic_used<k.traffic_limit)"
        }
        "none" => "k.id IS NULL",
        "expired" => "k.expires_at<=CURRENT_TIMESTAMP",
        "soon" => "k.expires_at BETWEEN CURRENT_TIMESTAMP AND datetime('now','+3 days')",
        "empty" => "k.traffic_limit>0 AND k.traffic_used>=k.traffic_limit",
        "server" => "k.server_id=?1",
        "tariff" => "k.tariff_id=?1",
        "lang" => {
            "coalesce(nullif(e.language,''),(SELECT value FROM settings WHERE key='installation_language'))=?1"
        }
        "dates" => "date(u.created_at) BETWEEN date(substr(?1,1,10)) AND date(substr(?1,12,10))",
        "user" => "u.id=?1",
        "all" => "1",
        "paid" | "unpaid" | "trial" if !edition::free(c)? => match a {
            "paid" => {
                "EXISTS(SELECT 1 FROM payments WHERE user_id=u.id AND status='paid' AND payable_amount_minor>0)"
            }
            "unpaid" => {
                "NOT EXISTS(SELECT 1 FROM payments WHERE user_id=u.id AND status='paid' AND payable_amount_minor>0)"
            }
            _ => "EXISTS(SELECT 1 FROM trial_activations WHERE user_id=u.id)",
        },
        _ => bail!(Fault(BAD)),
    };
    let topic = if v["topic"] == "news" { "news" } else { "ads" };
    rows(
        c,
        &format!(
            "SELECT DISTINCT u.id,e.email,(e.telegram=1 AND u.telegram_id IS NOT NULL AND u.is_bot_blocked=0) tg FROM contact e JOIN users u ON e.user_id=u.id LEFT JOIN vpn_keys k ON k.user_id=u.id WHERE ?1 IS NOT NULL AND u.merged_into_user_id IS NULL AND u.is_banned=0 AND u.deletion_pending=0 AND e.email IS NOT NULL AND e.mail=1 AND e.{topic}=1 AND ({key})"
        ),
        [s(&v["filter"])],
    )
}
fn launch(c: &Connection, d: &Value, amount: usize) -> Result<i64> {
    let people = audience(c, d)?;
    require(
        !people.is_empty()
            && amount == people.len()
            && !s(&d["subject"]).is_empty()
            && !s(&d["body"]).is_empty(),
        BAD,
    )?;
    c.execute("INSERT INTO mail_runs(state,audience,channel,topic,material,starts) VALUES('running',?,?,?,?,?)",params![s(&d["audience"]),s(&d["channel"]),s(&d["topic"]),d.to_string(),n(&d["starts"])])?;
    let run = c.last_insert_rowid();
    for p in people {
        for ch in ["email", "telegram"] {
            if ch == "telegram" && (d["channel"] != "both" || p["tg"] != 1) {
                continue;
            }
            c.execute("INSERT INTO mail_queue(user_id,email,kind,priority,campaign,channel) VALUES(?,?,'campaign',2,?,?)",params![n(&p["id"]),s(&p["email"]),run,ch])?;
        }
    }
    Ok(run)
}
fn button(label: &str, cmd: &str) -> Vec<Value> {
    vec![btn(label, &format!("admin_email:{cmd}"))]
}
fn ready(v: &Value) -> bool {
    !s(&v["host"]).is_empty() && s(&v["from"]).parse::<Mailbox>().is_ok()
}
fn prompt(text: &str, field: &str, back: &str) -> Value {
    let mut out = page(text, vec![button("⬅️ Назад", back)]);
    out["_next"] = json!(format!("admin_email:save:{field}"));
    out
}
fn status_label(state: &str) -> &str {
    match state {
        "running" => "В работе",
        "pending" => "Ожидает",
        "paused" => "На паузе",
        "failed" => "Ошибка",
        "accepted" => "Принято",
        "unknown" => "Нет подтверждения",
        "completed" => "Завершена",
        "sending" => "Отправляется",
        "cancelled" => "Отменена",
        "skipped" => "Пропущено",
        _ => state,
    }
}
fn test_address(c: &Connection, chat: i64) -> Result<String> {
    let saved = setting(c, &format!("mail_test_address_{chat}"))?;
    if !saved.is_empty() {
        return Ok(saved);
    }
    let contact = one(
        c,
        "SELECT e.email FROM users u JOIN contact e ON e.user_id=u.id WHERE u.telegram_id=? AND e.verified_at IS NOT NULL AND u.merged_into_user_id IS NULL AND u.deletion_pending=0",
        [chat],
    )?;
    Ok(s(&contact["email"]).to_string())
}
fn test_prompt(c: &Connection, chat: i64, draft: bool) -> Result<Value> {
    let back = if draft { "draft" } else { "campaigns" };
    let field = if draft { "test:draft" } else { "test" };
    let saved = test_address(c, chat)?;
    let mut out = prompt(
        "📨 <b>Тестовое письмо</b>\n\nПришлите свой email одним сообщением. Письмо получит только этот адрес.",
        field,
        back,
    );
    if !saved.is_empty() {
        out["text"] = json!(
            "📨 <b>Тестовое письмо</b>\n\nНажмите на адрес ниже или пришлите другой email. Письмо получит только выбранный адрес."
        );
        out["reply_markup"]["inline_keyboard"] = json!([
            button(
                &format!("📨 Отправить на {saved}"),
                &format!("again:{back}:{}", &digest(&saved)[..12])
            ),
            button("⬅️ Назад", back)
        ]);
    }
    Ok(out)
}
fn missing_smtp() -> Value {
    page(
        "📧 Почтовый сервер ещё не настроен.\n\nУкажите сервер SMTP и адрес отправителя. Можно также открыть пункт 14 установщика на сервере.",
        vec![
            button("⚙️ Настроить SMTP", "config"),
            button("⬅️ К почте", "campaigns"),
        ],
    )
}
fn send_test(
    c: &Connection,
    cfg: &Value,
    chat: i64,
    to: &str,
    draft: Option<&Value>,
) -> Result<Value> {
    if !ready(cfg) {
        return Ok(missing_smtp());
    }
    let Ok(addr) = address(to) else {
        let mut out = test_prompt(c, chat, draft.is_some())?;
        out["text"] =
            json!("Не получилось прочитать email. Пришлите один адрес, например name@example.org.");
        return Ok(out);
    };
    let mut material = if let Some(d) = draft {
        if s(&d["subject"]).is_empty() || s(&d["body"]).is_empty() {
            return Ok(page(
                "Сначала укажите тему и текст.",
                vec![button("⬅️ К письму", "draft")],
            ));
        }
        d.clone()
    } else {
        json!({"subject":"Проверка почты WTPN","title":"Почта работает","body":"Это тестовое письмо из вашего бота WTPN."})
    };
    material["test_admin"] = json!(chat);
    material["draft_test"] = json!(draft.is_some());
    let last = format!("mail_test_time_{chat}");
    if setting(c, &last)?.parse::<i64>().unwrap_or_default() > now() - 3 {
        return Ok(page(
            "Подождите несколько секунд перед повторным тестом.",
            vec![button(
                "⬅️ Назад",
                if draft.is_some() {
                    "draft"
                } else {
                    "campaigns"
                },
            )],
        ));
    }
    set(c, &last, &now().to_string())?;
    set(c, &format!("mail_test_address_{chat}"), &addr)?;
    c.execute(
        "INSERT INTO mail_queue(email,kind,payload,unique_ref) VALUES(?,'test',?,?)",
        params![addr, material.to_string(), format!("test:{}", token(16))],
    )?;
    let mut kb = vec![];
    if draft.is_some() {
        kb.push(button("⬅️ К письму", "draft"))
    }
    if cfg["enabled"] != true {
        kb.push(button("🟢 Включить почту", "on"))
    }
    kb.push(button("⬅️ К почте", "campaigns"));
    Ok(page(
        &format!(
            "📨 Отправляю только на <b>{}</b>.\nРезультат придёт сюда отдельным сообщением.{}",
            html(&addr),
            if cfg["enabled"] != true {
                "\nОстальная почта выключена."
            } else {
                ""
            }
        ),
        kb,
    ))
}
fn input_help(field: &str) -> (&'static str, &'static str) {
    match field {
        "subject:draft" => ("✏️ Пришлите тему письма одной строкой.", "draft"),
        "body:draft" => (
            "📝 Пришлите текст письма одним сообщением до 1800 символов.",
            "draft",
        ),
        "starts:draft" => (
            "🕘 Пришлите дату и время UTC в формате 2027-01-30 12:00.",
            "draft",
        ),
        "filter:draft" => (
            "Пришлите ID, код языка или две даты в формате YYYY-MM-DD YYYY-MM-DD.",
            "audience",
        ),
        "language" | "language_draft:draft" => (
            "Пришлите код языка, например ru или en.",
            if field == "language" {
                "templates"
            } else {
                "advanced"
            },
        ),
        "links:draft" => (
            "Пришлите кнопки по одной на строке, например Открыть | https://example.org",
            "advanced",
        ),
        "password" => (
            "Пришлите пароль приложения. Бот попытается удалить сообщение. Для ввода без Telegram используйте пункт 14 установщика.",
            "config",
        ),
        "host" => (
            "Пришлите адрес SMTP-сервера, например smtp.example.org.",
            "config",
        ),
        "from" => (
            "Пришлите email отправителя, например mail@example.org.",
            "config",
        ),
        "username" => (
            "Пришлите логин SMTP. Обычно это полный email отправителя.",
            "config",
        ),
        "port" => (
            "Пришлите номер порта SMTP. Обычно 465 для TLS или 587 для STARTTLS.",
            "config",
        ),
        "tls" => ("Пришлите TLS или STARTTLS.", "config"),
        _ => (
            "Пришлите новое значение. Дефис очищает необязательное поле.",
            if field.ends_with(":draft") {
                "advanced"
            } else if field.contains(':') {
                "templates"
            } else {
                "config"
            },
        ),
    }
}
fn menu(c: &Connection, app: &App, chat: i64, cmd: &str, input: &str) -> Result<Value> {
    let mut args = cmd.split(':').skip(1);
    let mut op = args.next().unwrap_or("");
    let k = args.next().unwrap_or("");
    let arg = args.next().unwrap_or("");
    let mut cfg = options(c, &app.cfg)?;
    let mut title = String::new();
    let mut kb = vec![];
    let mut back = "admin_email";
    let draft = format!("mail_draft_{chat}");
    let mut d = stored(c, &draft)?;
    let mut lang = setting(c, &format!("template_lang_{chat}"))?;
    if lang.is_empty() {
        lang = app.lang.clone();
    }
    if op == "edit" && k == "test" {
        return if ready(&cfg) {
            test_prompt(c, chat, arg == "draft")
        } else {
            Ok(missing_smtp())
        };
    }
    if op == "again" {
        let saved = test_address(c, chat)?;
        if saved.is_empty() || arg != &digest(&saved)[..12] {
            return test_prompt(c, chat, k == "draft");
        }
        return send_test(c, &cfg, chat, &saved, (k == "draft").then_some(&d));
    }
    if op == "save" {
        if k == "test" {
            return send_test(c, &cfg, chat, input, (arg == "draft").then_some(&d));
        }
        if arg == "draft" {
            require(
                !input.contains("%amount%") && !input.contains("%currency%"),
                BAD,
            )?;
            if matches!(k, "subject" | "body") {
                require(
                    !input.is_empty()
                        && input != "-"
                        && (k != "subject"
                            || (!input.contains(['\n', '\r']) && input.chars().count() <= 120)),
                    BAD,
                )?;
            }
        }
        if FIELDS.iter().any(|f| f.0 == k) && arg.is_empty() {
            let previous = cfg[k].clone();
            field(&mut cfg, k, input, &app.cfg)?;
            if matches!(k, "host" | "username")
                && previous != cfg[k]
                && !s(&cfg["username"]).is_empty()
            {
                cfg["enabled"] = json!(false);
                title.push_str("🔒 Изменился сервер или логин. Введите пароль приложения заново и включите почту.\n\n");
            } else {
                title.push_str("✅ Сохранено\n")
            }
            set(c, "mail_options", &cfg.to_string())?;
            op = "config";
        } else if k == "language" {
            db::seed(input, false)?;
            lang = input.into();
            set(c, &format!("template_lang_{chat}"), input)?;
            op = "templates";
        } else {
            require(input.chars().count() <= 1800, BAD)?;
            if k == "image" || (k == "url" && input != "%website_url%" && input != "%support_url%")
            {
                require(input == "-" || edition::valid(input), BAD)?;
            }
            if k == "format" {
                require(matches!(input, "text" | "html"), BAD)?;
            }
            if arg == "draft" {
                if k == "language_draft" {
                    db::seed(input, false)?;
                    d["language"] = json!(input);
                } else if k == "starts" {
                    d[k] = json!(
                        chrono::NaiveDateTime::parse_from_str(input, "%Y-%m-%d %H:%M")
                            .map_err(|_| Fault(BAD))?
                            .and_utc()
                            .timestamp()
                    );
                    require(n(&d[k]) > now(), BAD)?;
                } else if k == "filter" {
                    match s(&d["audience"]) {
                        "lang" => {
                            db::seed(input, false)?;
                        }
                        "dates" => {
                            let (a, b) = input.split_once(' ').ok_or(Fault(BAD))?;
                            require(
                                chrono::NaiveDate::parse_from_str(a, "%Y-%m-%d")?
                                    <= chrono::NaiveDate::parse_from_str(b, "%Y-%m-%d")?
                                    && input.len() == 21,
                                BAD,
                            )?;
                        }
                        _ => require(input.parse::<i64>()? > 0, BAD)?,
                    }
                    d[k] = json!(input);
                } else {
                    require(PARTS.iter().any(|x| x.0 == k), BAD)?;
                    d[k] = json!(if input == "-" { "" } else { input });
                }
                if k == "subject" && s(&d["body"]).is_empty() {
                    set(c, &draft, &d.to_string())?;
                    return Ok(prompt(
                        "📝 <b>Шаг 2 из 2</b>\n\nПришлите текст письма одним сообщением до 1800 символов. Затем покажу предпросмотр.",
                        "body:draft",
                        "draft",
                    ));
                }
                op = "draft";
            } else {
                require(
                    EVENTS.iter().any(|x| x.0 == arg)
                        && PARTS.iter().any(|x| x.0 == k)
                        && (!app.cfg.free() || !commercial(arg)),
                    BAD,
                )?;
                require(
                    commercial(arg)
                        || (!input.contains("%amount%") && !input.contains("%currency%")),
                    BAD,
                )?;
                let name = format!("mail_tpl_{arg}_{lang}");
                let mut v = stored(c, &name)?;
                v[k] = json!(if input == "-" { "" } else { input });
                set(c, &name, &v.to_string())?;
                op = "templates";
            }
        }
    }
    if op == "preset" {
        require(matches!(k, "465" | "587"), BAD)?;
        field(&mut cfg, "port", k, &app.cfg)?;
        field(
            &mut cfg,
            "tls",
            if k == "465" { "tls" } else { "starttls" },
            &app.cfg,
        )?;
        set(c, "mail_options", &cfg.to_string())?;
        op = "config";
    }
    if matches!(op, "on" | "off" | "enable") {
        cfg["enabled"] = json!(op == "on" || op == "enable" && cfg["enabled"] != true);
        if cfg["enabled"] == true && !ready(&cfg) {
            return Ok(missing_smtp());
        }
        if cfg["enabled"] == true {
            transport(&app.cfg, &cfg)?;
            s(&cfg["from"]).parse::<Mailbox>()?;
        }
        set(c, "mail_options", &cfg.to_string())?;
        op = if k == "draft" {
            "draft"
        } else if k == "config" {
            "config"
        } else if op == "on" && k.is_empty() {
            "campaigns"
        } else {
            ""
        };
    }
    if op == "toggle" {
        require(
            EVENTS.iter().any(|x| x.0 == k)
                && !matches!(k, "verify" | "otp")
                && (!app.cfg.free() || !commercial(k)),
            BAD,
        )?;
        let f = format!("disable_{k}");
        set(c, &f, if setting(c, &f)? == "1" { "0" } else { "1" })?;
        op = "templates";
    }
    if matches!(op, "new" | "replace") {
        require(matches!(k, "both" | "email"), BAD)?;
        if op == "new"
            && d["channel"].is_string()
            && (!s(&d["subject"]).is_empty() || !s(&d["body"]).is_empty())
        {
            return Ok(page(
                "У вас есть черновик. Что с ним сделать?",
                vec![
                    button("📝 Продолжить черновик", "draft"),
                    button("Создать новый вместо него", &format!("replace:{k}")),
                    button("⬅️ Назад", "campaigns"),
                ],
            ));
        }
        d = json!({"channel":k,"topic":"news","audience":"all","format":"text","language":lang,"nonce":token(12)});
        set(c, &draft, &d.to_string())?;
        return Ok(prompt(
            "✉️ <b>Шаг 1 из 2</b>\n\nПришлите тему письма одной строкой до 120 символов.\n\nПо умолчанию выбраны подписчики новостей. Получателей можно изменить перед отправкой.",
            "subject:draft",
            "campaigns",
        ));
    }
    if op == "now" {
        d["starts"] = json!(0);
        op = "draft";
    }
    if op == "aud" {
        require(
            AUD.iter()
                .enumerate()
                .any(|(i, f)| f.0 == k && (i < 11 || !app.cfg.free())),
            BAD,
        )?;
        d["audience"] = json!(k);
        d["filter"] = json!("");
        let text = match k {
            "server" => "Пришлите номер сервера.",
            "tariff" => "Пришлите номер тарифа.",
            "user" => "Пришлите внутренний ID пользователя.",
            "lang" => "Пришлите код языка, например ru или en.",
            "dates" => "Пришлите две даты, например 2026-01-01 2026-12-31.",
            _ => "",
        };
        if !text.is_empty() {
            set(c, &draft, &d.to_string())?;
            return Ok(prompt(text, "filter:draft", "audience"));
        }
        op = "draft";
    }
    if op == "topic" {
        d["topic"] = json!(if d["topic"] == "ads" { "news" } else { "ads" });
        op = "draft";
    }
    match op {
        "config" | "details" => {
            let advanced = op == "details";
            title.push_str("⚙️ <b>Настройка SMTP</b>\nУкажите сервер, логин, пароль приложения и email отправителя. Для ввода пароля без Telegram используйте пункт 14 установщика.\n");
            title.push_str(if cfg["enabled"] == true {
                "🟢 Почта включена"
            } else {
                "🔴 Почта выключена"
            });
            if !advanced {
                title.push_str(&format!(
                    "\nПорт {} · {}",
                    cfg["port"],
                    s(&cfg["tls"]).to_uppercase()
                ));
                kb.push(vec![
                    btn("465 · TLS", "admin_email:preset:465"),
                    btn("587 · STARTTLS", "admin_email:preset:587"),
                ]);
            } else {
                back = "admin_email:config";
            }
            for (key, label) in FIELDS {
                if advanced == matches!(*key, "host" | "username" | "password" | "from") {
                    continue;
                }
                let value = if *key == "password" {
                    "••••••".to_string()
                } else if let Some(num) = cfg[*key].as_i64() {
                    num.to_string()
                } else {
                    s(&cfg[*key]).to_string()
                };
                kb.push(button(
                    &format!("{label} · {}", if value.is_empty() { "—" } else { &value }),
                    &format!("edit:{key}"),
                ));
            }
            if !advanced {
                kb.push(button("Дополнительные настройки", "details"));
            }
            if ready(&cfg) && !advanced {
                kb.insert(0, button("📨 Отправить тест себе", "edit:test"));
                if cfg["enabled"] != true {
                    kb.insert(1, button("🟢 Включить почту", "on"))
                }
            }
        }
        "templates" => {
            title = format!("📧 Почтовые шаблоны · {lang}");
            kb.push(button("🌐 Язык шаблонов", "edit:language"));
            for (key, label) in EVENTS {
                if !app.cfg.free() || !commercial(key) {
                    let mark = if setting(c, &format!("disable_{key}"))? == "1" {
                        "⚪"
                    } else {
                        "🟢"
                    };
                    kb.push(button(&format!("{mark} {label}"), &format!("tpl:{key}")));
                }
            }
        }
        "tpl" => {
            require(
                EVENTS.iter().any(|x| x.0 == k) && (!app.cfg.free() || !commercial(k)),
                BAD,
            )?;
            let v = template(c, k, &lang)?;
            title = format!(
                "{} · {lang}\n{}\n{}",
                html(s(&v["subject"])),
                html(s(&v["title"])),
                html(s(&v["body"]))
            );
            for (part, label) in &PARTS[..6] {
                kb.push(button(label, &format!("edit:{part}:{k}")));
            }
            if !matches!(k, "otp" | "verify") {
                kb.push(button("Включить / отключить", &format!("toggle:{k}")));
            }
            back = "admin_email:templates";
        }
        "campaigns" => {
            title = "📧 <b>Почта и рассылки</b>".into();
            if !ready(&cfg) {
                title.push_str("\n\nДля писем сначала настройте SMTP.");
                kb.push(button("⚙️ Настроить SMTP", "config"));
            } else if cfg["enabled"] != true {
                title.push_str("\n\n🔴 Почта выключена. Тест себе доступен.");
                kb.push(button("🟢 Включить почту", "on"));
            } else {
                title.push_str(&format!("\n🟢 Отправитель — {}", html(s(&cfg["from"]))));
            }
            kb.push(button("📨 Отправить тест себе", "edit:test"));
            if d["channel"].is_string() {
                kb.push(button("📝 Продолжить черновик", "draft"))
            }
            kb.push(button("✉️ Новая рассылка по почте", "new:email"));
            kb.push(button("📢 Telegram + почта", "new:both"));
            kb.push(vec![btn("✈️ Только Telegram", "admin_broadcast")]);
            kb.push(button("📋 История и очередь", "history"));
            kb.push(button("⚙️ Настройки почты", ""));
            back = "admin_panel";
        }
        "audience" => {
            title =
                "👥 Кто получит письмо?\nУчитывается согласие на выбранный тип рассылки.".into();
            for (i, (key, label)) in AUD.iter().enumerate() {
                if i < 11 || !app.cfg.free() {
                    kb.push(button(label, &format!("aud:{key}")));
                }
            }
            back = "admin_email:draft";
        }
        "advanced" => {
            title = "⚙️ Оформление письма\nВсе поля здесь необязательны.".into();
            for (key, label) in PARTS {
                if !matches!(key, "subject" | "body") {
                    kb.push(button(label, &format!("edit:{key}:draft")));
                }
            }
            kb.push(button(
                &format!("🌐 Язык · {}", s(&d["language"])),
                "edit:language_draft:draft",
            ));
            back = "admin_email:draft";
        }
        "draft" | "review" => {
            if !d["channel"].is_string() {
                return Ok(page(
                    "Активных черновиков нет.",
                    vec![
                        button("✉️ Создать рассылку", "new:email"),
                        button("⬅️ К почте", "campaigns"),
                    ],
                ));
            }
            set(c, &draft, &d.to_string())?;
            let count = audience(c, &d)?.len();
            let fp = digest(d.to_string());
            let channel = if d["channel"] == "both" {
                "Telegram + почта"
            } else {
                "Почта"
            };
            let topic = if d["topic"] == "ads" {
                "Реклама"
            } else {
                "Новости"
            };
            let group = AUD
                .iter()
                .find(|x| x.0 == s(&d["audience"]))
                .map(|x| x.1)
                .unwrap_or("Все");
            let scheduled = n(&d["starts"]) > now();
            let when = if scheduled {
                chrono::DateTime::from_timestamp(n(&d["starts"]), 0)
                    .ok_or(Fault(BAD))?
                    .format("%d.%m.%Y %H:%M UTC")
                    .to_string()
            } else {
                "Сразу".into()
            };
            let complete = !s(&d["subject"]).is_empty() && !s(&d["body"]).is_empty();
            if op == "review"
                && complete
                && count > 0
                && enabled(c, &app.cfg)?
                && !app.origin.is_empty()
                && arg == &fp[..16]
                && k.parse::<usize>().ok() == Some(count)
            {
                return Ok(page(
                    &format!(
                        "📢 <b>Подтвердите рассылку</b>\n\n{}\n{channel} · {topic}\n👥 Получателей — {count}\n🕘 {when}",
                        html(s(&d["subject"]))
                    ),
                    vec![
                        button(
                            if scheduled {
                                "✅ Запланировать"
                            } else {
                                "✅ Отправить сейчас"
                            },
                            &format!("send:{count}:{}", &digest(format!("confirm:{fp}"))[..16]),
                        ),
                        button("⬅️ К письму", "draft"),
                    ],
                ));
            }
            if op == "review" {
                title.push_str("Параметры изменились. Проверьте письмо ещё раз.\n\n")
            }
            title.push_str(&format!("✉️ <b>Предпросмотр</b> · {channel}\n👥 {group} {} · {topic} · {count} получателей\n🕘 {when}\n\n",html(s(&d["filter"]))));
            for key in [
                "subject",
                "title",
                "body",
                "signature",
                "image",
                "button",
                "url",
                "links",
            ] {
                let value = s(&d[key]);
                if !value.is_empty() {
                    let shown = html(
                        &value
                            .chars()
                            .take(if key == "body" { 1800 } else { 120 })
                            .collect::<String>(),
                    );
                    if key == "subject" {
                        title.push_str(&format!("<b>{shown}</b>\n\n"))
                    } else {
                        title.push_str(&shown);
                        title.push('\n');
                    }
                }
            }
            if complete {
                kb.push(button("📨 Отправить тест себе", "edit:test:draft"));
            }
            if !ready(&cfg) {
                title.push_str("\nСначала настройте почтовый сервер.");
                kb.push(button("⚙️ Настроить SMTP", "config"))
            } else if cfg["enabled"] != true {
                title.push_str("\nПочта выключена. Можно отправить тест себе.");
                kb.push(button("🟢 Включить почту", "on:draft"))
            } else if app.origin.is_empty() {
                title.push_str("\nДля рассылки нужен сайт со ссылкой отписки. Настройте его в пункте 7 установщика.")
            } else if count == 0 {
                title.push_str("\nНет получателей с согласием на эту рассылку. Проверьте аудиторию. Тест себе доступен без подписчиков.")
            } else if complete {
                kb.push(button(
                    &format!("📢 К отправке · {count}"),
                    &format!("review:{count}:{}", &fp[..16]),
                ))
            }
            if !complete {
                title.push_str("\nДобавьте тему и текст письма.");
            }
            kb.push(vec![
                btn("✏️ Тема", "admin_email:edit:subject:draft"),
                btn("📝 Текст", "admin_email:edit:body:draft"),
            ]);
            kb.push(button("👥 Выбрать получателей", "audience"));
            kb.push(button(
                if d["topic"] == "ads" {
                    "Сменить на новости"
                } else {
                    "Сменить на рекламу"
                },
                "topic",
            ));
            kb.push(button(
                if scheduled {
                    "🕘 Изменить время"
                } else {
                    "🕘 Отложить отправку"
                },
                "edit:starts:draft",
            ));
            if scheduled {
                kb.push(button("Снять расписание", "now"));
            }
            kb.push(button("⚙️ Оформление и язык", "advanced"));
            back = "admin_email:campaigns";
        }
        "history" => {
            title = "📋 Последние рассылки".into();
            for r in rows(
                c,
                "SELECT id,state FROM mail_runs ORDER BY id DESC LIMIT 40",
                [],
            )? {
                kb.push(button(
                    &format!("№{} · {}", r["id"], status_label(s(&r["state"]))),
                    &format!("run:{}", r["id"]),
                ));
            }
            back = "admin_email:campaigns";
        }
        "send" | "run" | "pause" | "resume" | "cancel" => {
            let id = if op == "send" {
                require(
                    enabled(c, &app.cfg)?
                        && !app.origin.is_empty()
                        && arg == &digest(format!("confirm:{}", digest(d.to_string())))[..16],
                    BAD,
                )?;
                let run = launch(c, &d, k.parse()?)?;
                set(c, &draft, "{}")?;
                run
            } else {
                k.parse::<i64>()?
            };
            if op == "cancel" {
                c.execute(
                    "UPDATE mail_queue SET state='cancelled' WHERE state='pending' AND campaign=?",
                    [id],
                )?;
            }
            if op != "send" && op != "run" {
                c.execute(
                    "UPDATE mail_runs SET state=? WHERE id=? AND state IN ('running','paused')",
                    params![
                        match op {
                            "pause" => "paused",
                            "resume" => "running",
                            _ => "cancelled",
                        },
                        id
                    ],
                )?;
            }
            let r = one(
                c,
                "SELECT count(*) total,count(DISTINCT user_id) users,sum(state='accepted' AND channel='email') smtp,sum(state='accepted' AND channel='telegram') tg,sum(state IN ('failed','unknown')) errors,sum(state IN ('pending','sending')) waiting FROM mail_queue WHERE campaign=?",
                [id],
            )?;
            let state = one(c, "SELECT state FROM mail_runs WHERE id=?", [id])?;
            title = format!(
                "📧 №{id} · {}\nПолучателей — {}\nПринято SMTP — {}\nTelegram — {}\nОшибок или без подтверждения — {}\nОжидают — {}\nПрогресс — {}%",
                status_label(s(&state["state"])),
                r["users"],
                r["smtp"],
                r["tg"],
                r["errors"],
                r["waiting"],
                100 - 100 * n(&r["waiting"]) / n(&r["total"]).max(1)
            );
            if n(&r["waiting"]) > 0 && matches!(s(&state["state"]), "running" | "paused") {
                if state["state"] == "paused" {
                    kb.push(button("▶️ Продолжить", &format!("resume:{id}")))
                } else {
                    kb.push(button("⏸ Пауза", &format!("pause:{id}")))
                }
                kb.push(button("⛔ Отменить", &format!("cancel:{id}")));
                kb.push(button("🔄 Обновить", &format!("run:{id}")));
            }
            back = "admin_email:history";
        }
        "stats" => {
            title = "Принятие SMTP не гарантирует доставку.\n".into();
            for r in rows(
                c,
                "SELECT state,count(*) total FROM mail_queue WHERE channel='email' GROUP BY state",
                [],
            )? {
                title.push_str(&format!(
                    "{} · {}\n",
                    status_label(s(&r["state"])),
                    r["total"]
                ));
            }
        }
        _ => {
            title.push_str(&format!(
                "📧 Почтовый сервер · {}\n{} · {} · {}\n{} &lt;{}&gt;\nПароль ••••••••",
                if cfg["enabled"] == true {
                    "🟢"
                } else {
                    "🔴"
                },
                html(s(&cfg["host"])),
                cfg["port"],
                s(&cfg["tls"]),
                html(s(&cfg["name"])),
                html(s(&cfg["from"]))
            ));
            for (a, l) in [
                ("config", "⚙️ Настроить SMTP"),
                ("check", "🔄 Проверить подключение"),
                if cfg["enabled"] == true {
                    ("off", "🔴 Выключить почту")
                } else {
                    ("on", "🟢 Включить почту")
                },
                ("edit:test", "📨 Отправить тест себе"),
                ("stats", "📊 Статистика"),
                ("templates", "📧 Почтовые шаблоны"),
                ("campaigns", "📢 Рассылки"),
            ] {
                kb.push(button(l, a));
            }
            back = "admin_email:campaigns";
        }
    }
    kb.push(vec![btn("⬅️ Назад", back)]);
    Ok(page(&title, kb))
}
pub async fn admin(app: &App, chat: i64, cmd: &str, msg: &Value, prev: &Value) -> Result<Value> {
    if let Some(field) = cmd.strip_prefix("admin_email:edit:")
        && !matches!(field, "test" | "test:draft")
    {
        let (text, back) = input_help(field);
        telegram::remember(
            app,
            chat,
            json!({"next":format!("admin_email:save:{field}")}),
        )
        .await;
        return Ok(page(text, vec![button("⬅️ Назад", back)]));
    }
    if cmd == "admin_email:check" {
        let state = app.clone();
        let v = db::run(&app.db, move |c| options(c, &state.cfg)).await?;
        let good = match transport(&app.cfg, &v) {
            Ok(t) => t.test_connection().await.unwrap_or(false),
            Err(_) => false,
        };
        return Ok(page(
            if good {
                "✅ SMTP подключён"
            } else {
                "Не удалось подключиться к SMTP"
            },
            vec![button("Назад", "")],
        ));
    }
    if cmd.starts_with("admin_email:save:") {
        require(prev["next"] == cmd, "access_denied")?;
    }
    if cmd == "admin_email:save:password" {
        let _ = telegram::call(
            app,
            "deleteMessage",
            json!({"chat_id":chat,"message_id":msg["message_id"]}),
        )
        .await;
    }
    let state = app.clone();
    let cmd = cmd.to_string();
    let val = s(&msg["text"]).trim().to_string();
    let input = cmd.strip_prefix("admin_email:save:").map(str::to_string);
    let mut out = db::run(&app.db, move |c| {
        let tx = c.transaction()?;
        let out = menu(&tx, &state, chat, &cmd, &val)?;
        tx.commit()?;
        Ok(out)
    })
    .await
    .or_else(|e| -> Result<Value> {
        if let Some(field) = input {
            let (hint, back) = input_help(&field);
            Ok(prompt(
                &format!("Не удалось сохранить. {hint}"),
                &field,
                back,
            ))
        } else {
            Err(e)
        }
    })?;
    if let Some(next) = out.as_object_mut().and_then(|o| o.remove("_next")) {
        telegram::remember(app, chat, json!({"next":next})).await;
    }
    Ok(out)
}

#[test]
fn consent_and_delivery_channels() -> Result<()> {
    let c = db::open(Path::new(":memory:"), "en")?;
    for id in 1..=4 {
        let uid = db::user(&c, &json!({"id":id}), "")?;
        c.execute(
            "INSERT INTO contact(user_id,email,telegram,news,mail) VALUES(?,?,?,?,?)",
            params![
                uid,
                format!("qa{id}@example.test"),
                id != 2,
                id != 3,
                id != 4
            ],
        )?;
    }
    let mut draft =
        json!({"topic":"news","audience":"all","channel":"both","subject":"Hello","body":"Hi"});
    assert!(launch(&c, &draft, 3).is_err());
    launch(&c, &draft, 2)?;
    assert_eq!(
        one(
            &c,
            "SELECT count(*) n FROM mail_queue WHERE channel='telegram'",
            []
        )?["n"],
        1
    );
    assert_eq!(
        one(
            &c,
            "SELECT count(*) n FROM mail_queue WHERE channel='email'",
            []
        )?["n"],
        2
    );
    draft["topic"] = json!("ads");
    assert!(audience(&c, &draft)?.is_empty());
    for (filter, _) in AUD {
        draft["audience"] = json!(filter);
        audience(&c, &draft)?;
    }
    set(&c, "wtpn_edition", "free")?;
    assert!(audience(&c, &draft).is_err());
    Ok(())
}
