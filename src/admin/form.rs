use super::*;
use serde::{Deserialize, Serialize};
const BAD: &str = "action_unavailable";
#[derive(Serialize, Deserialize)]
struct Form {
    target: String,
    back: String,
    nonce: String,
    answers: Vec<String>,
}
#[derive(Clone, Copy, PartialEq)]
enum Field {
    Group,
    Parent,
    Name,
    Price,
    Unit,
    Length,
    Activation,
    Traffic,
    Devices,
    Days,
    Code,
    Discount,
    Expiry,
    Validity,
    Limit,
    Count,
    Currency,
    Rate,
}
use Field::*;
impl Field {
    fn label(self) -> &'static str {
        match self {
            Group => "Тарифная группа",
            Parent => "Родительская группа",
            Name => "Название тарифа",
            Price => "Цена",
            Unit => "Единица срока",
            Length => "Срок",
            Activation => "Начало действия",
            Traffic => "Трафик в ГиБ",
            Devices => "Количество устройств",
            Days => "Срок в днях",
            Code => "Код",
            Discount => "Скидка в процентах",
            Expiry => "Срок действия",
            Validity => "Срок в днях",
            Limit => "Количество активаций",
            Count => "Количество купонов",
            Currency => "Код валюты",
            Rate => "Курс",
        }
    }
    fn hint(self) -> &'static str {
        match self {
            Name => "Введите название тарифа.",
            Price => "Введите стоимость, например 199,90. Для бесплатного тарифа введите 0.",
            Length => "Введите число от 1 до 36500.",
            Traffic | Devices | Days | Limit => "Введите целое число. 0 — без ограничений.",
            Code => "Введите код из латинских букв и цифр.",
            Discount => "Введите число от 0 до 100.",
            Expiry => "Введите число дней или дату ГГГГ-ММ-ДД. 0 — бессрочно.",
            Validity => "Введите количество дней, минимум 1.",
            Count => "Введите количество от 1 до 500.",
            Currency => "Введите код валюты, например USD.",
            Rate => "Сколько единиц выбранной валюты стоит одна единица базовой валюты?",
            _ => "Выберите вариант ниже.",
        }
    }
    fn valid(self, x: &str) -> bool {
        let number = |lo, hi| x.parse::<i64>().is_ok_and(|v| (lo..=hi).contains(&v));
        match self {
            Name => {
                !x.is_empty()
                    && x.chars().count() <= 100
                    && !x.contains('|')
                    && !x.contains(char::is_control)
            }
            Price | Rate => x
                .replace(',', ".")
                .parse::<rust_decimal::Decimal>()
                .is_ok_and(|v| {
                    if self == Rate {
                        v > rust_decimal::Decimal::ZERO
                    } else {
                        v >= rust_decimal::Decimal::ZERO
                            && v.checked_mul(100.into())
                                .is_some_and(|p| p.fract().is_zero() && i64::try_from(p).is_ok())
                    }
                }),
            Length => number(1, 36500),
            Days => number(0, 36500),
            Traffic => number(0, 10000000),
            Devices => number(0, 999),
            Discount => number(0, 100),
            Count => number(1, 500),
            Limit => number(0, i64::MAX),
            Validity => number(1, 3652058),
            Expiry => promotions::expiry(x).is_ok(),
            Code => !x.is_empty() && x.len() <= 256 && x.bytes().all(|b| b.is_ascii_alphanumeric()),
            Currency => finance::valid_currency(&x.to_ascii_uppercase()),
            _ => false,
        }
    }
}
impl Form {
    fn plan(&self) -> (&'static str, &'static [Field]) {
        match self.target.as_str() {
            "admin_newtariff" => (
                "Новый тариф",
                &[
                    Group, Name, Price, Unit, Length, Activation, Traffic, Devices,
                ],
            ),
            "admin_coupon_generate" => ("Партия купонов", &[Discount, Validity, Count]),
            "admin_newpromo:promo" => ("Промокод", &[Code, Discount, Expiry, Limit]),
            "admin_newpromo:coupon" => ("Одноразовый купон", &[Code, Discount, Validity]),
            "admin_rate_save" => ("Курс валюты", &[Currency, Rate]),
            v if v.starts_with("admin_store:term:") => ("Срок тарифа", &[Unit, Length, Activation]),
            v if v.starts_with("admin_store:parent:") => ("Объединение подписок", &[Parent]),
            v if v.starts_with("admin_store:groupid:") => ("Группа тарифа", &[Group]),
            _ => ("Индивидуальная подписка", &[Traffic, Days, Devices]),
        }
    }
    fn payload(&self) -> String {
        let a = &self.answers;
        match self.target.as_str() {
            "admin_newtariff" => format!(
                "{}|{} {}|{}|{}|{}|{}|{}",
                a[1], a[4], a[3], a[2], a[6], a[7], a[0], a[5]
            ),
            "admin_newpromo:coupon" => format!("{}|1", a.join("|")),
            v if v.starts_with("admin_newpromo") || v == "admin_coupon_generate" => a.join("|"),
            v if v.starts_with("admin_store:term:") => format!("{} {} {}", a[1], a[0], a[2]),
            _ => a.join(" "),
        }
    }
}
fn options(f: Field, groups: &[(String, String)]) -> Vec<(String, String)> {
    let choices = match f {
        Unit => vec![
            ("hour", "Часы"),
            ("day", "Дни"),
            ("month", "Месяцы"),
            ("forever", "Бессрочно"),
        ],
        Activation => vec![
            ("immediate", "Сразу"),
            ("first_use", "При первом подключении"),
        ],
        Group | Parent => return groups.to_vec(),
        Traffic | Devices | Days | Limit | Expiry => vec![("0", "Без ограничений")],
        _ => vec![],
    };
    choices
        .into_iter()
        .map(|(v, l)| (v.into(), l.into()))
        .collect()
}
pub(super) async fn handle(
    app: &App,
    chat: i64,
    cmd: &str,
    msg: &Value,
    prev: Value,
) -> Result<Value> {
    let args = cmd.split(':').collect::<Vec<_>>();
    let mut form = if args[0] == "admin_step" {
        serde_json::from_value::<Form>(prev["form"].clone()).map_err(|_| Fault(BAD))?
    } else {
        let (target, back) = match args.as_slice() {
            ["admin_addtariff"] => ("admin_newtariff".into(), "admin_tariffs".into()),
            ["admin_coupon_batch"] => ("admin_coupon_generate".into(), "admin_codes:coupon".into()),
            ["admin_addpromo", kind @ ("coupon" | "promo")] => (
                format!("admin_newpromo:{kind}"),
                format!("admin_codes:{kind}"),
            ),
            ["admin_rate_edit"] => ("admin_rate_save".into(), "admin_rates".into()),
            ["admin_field", op @ ("term" | "groupid" | "parent"), id] => (
                format!("admin_store:{op}:{id}"),
                if *op == "parent" {
                    format!("admin_group:{id}")
                } else {
                    format!("admin_tariff:{id}")
                },
            ),
            ["admin_k", "custom", uid, ..] => {
                let num = |i| {
                    args.get(i)
                        .copied()
                        .unwrap_or("0")
                        .parse::<i64>()
                        .unwrap_or_default()
                };
                (
                    format!(
                        "admin_k:save_custom:{}:{}:{}:{}",
                        num(2),
                        num(3),
                        num(4),
                        num(5)
                    ),
                    if num(3) > 0 {
                        format!("admin_k:card:{uid}:{}", num(3))
                    } else {
                        format!("admin_user:{uid}")
                    },
                )
            }
            _ => return super::dispatch(app, chat, cmd, msg, prev).await,
        };
        Form {
            target,
            back,
            nonce: String::new(),
            answers: vec![],
        }
    };
    let (title, fields) = form.plan();
    let mut groups = Vec::new();
    if matches!(fields[0], Group | Parent) {
        let data = db::run(&app.db, |c| {
            rows(
                c,
                "SELECT id,name FROM tariff_groups ORDER BY sort_order,id",
                [],
            )
        })
        .await?;
        if fields[0] == Parent {
            groups.push(("0".into(), "Отключить объединение".into()));
        }
        for g in data {
            let id = n(&g["id"]).to_string();
            if fields[0] != Parent || !form.target.ends_with(&format!(":{id}")) {
                groups.push((id, s(&g["name"]).to_string()));
            }
        }
        if groups.is_empty() {
            return Ok(menu(
                app,
                "Сначала создайте тарифную группу.",
                vec![line("Создать группу", "admin_addgroup")],
                &form.back,
            ));
        }
    }
    let a = &mut form.answers;
    let mut invalid = false;
    let mut offset = 0;
    if args[0] == "admin_step" {
        require(args.get(1) == Some(&form.nonce.as_str()), BAD)?;
        let current = fields.get(a.len()).copied();
        match args.get(2).copied() {
            Some("back") => {
                let i = a.len().checked_sub(1).ok_or(Fault(BAD))?;
                if fields[i] == Activation && a[i - 1] == "0" {
                    a.truncate(i - 2);
                } else if fields[i] == Activation && a[i - 2] == "hour" {
                    a.truncate(i - 1);
                } else {
                    a.pop();
                }
            }
            Some("save") if current.is_none() => {
                let input = form.payload();
                let mut message = msg.clone();
                message["text"] = json!(input);
                return super::dispatch(
                    app,
                    chat,
                    &form.target,
                    &message,
                    json!({"next":form.target}),
                )
                .await;
            }
            Some("page") => {
                offset = args
                    .get(3)
                    .ok_or(Fault(BAD))?
                    .parse::<usize>()?
                    .min(groups.len())
            }
            Some("pick" | "text") => {
                let f = current.ok_or(Fault(BAD))?;
                let value = if args[2] == "pick" {
                    let v = *args.get(3).ok_or(Fault(BAD))?;
                    require(options(f, &groups).iter().any(|(key, _)| key == v), BAD)?;
                    v
                } else {
                    s(&msg["text"]).trim()
                };
                if args[2] == "pick" || f.valid(value) {
                    if value == "forever" && f == Unit {
                        a.extend(["day".into(), "0".into(), "immediate".into()]);
                    } else {
                        a.push(value.to_string());
                        if f == Length && a[a.len() - 2] == "hour" {
                            a.push("first_use".into());
                        }
                    }
                } else {
                    invalid = true;
                }
            }
            _ => bail!(Fault(BAD)),
        }
    }
    if form.target.starts_with("admin_k:save_custom:") && a.len() == fields.len() {
        let input = a.join(" ");
        return super::dispatch(
            app,
            chat,
            &form.target,
            &json!({"text":input}),
            json!({"next":form.target}),
        )
        .await;
    }
    let auto = groups.len() == 1 && form.target == "admin_newtariff";
    if auto && a.is_empty() {
        a.push(groups[0].0.clone());
    }
    form.nonce = token(8);
    let cb = |op: &str| format!("admin_step:{}:{op}", form.nonce);
    let mut text = format!("<b>{title}</b>\n");
    let mut kb = vec![];
    for (&f, v) in fields.iter().zip(a.iter()) {
        if f == Length && v == "0" {
            text.push_str("\nСрок — бессрочно");
            continue;
        }
        let shown = options(f, &groups)
            .into_iter()
            .find(|(k, _)| k == v)
            .map(|(_, l)| l)
            .unwrap_or_else(|| v.clone());
        text.push_str(&format!("\n{} — {}", f.label(), html(&shown)));
    }
    let mut next = None;
    if let Some(&f) = fields.get(a.len()) {
        if invalid {
            text.push_str("\n\n⚠️ Проверьте значение.");
        }
        text.push_str(&format!("\n\n<b>{}</b>\n{}", f.label(), f.hint()));
        if matches!(f, Price | Rate) {
            let base = db::run(&app.db, |c| setting(c, "base_currency")).await?;
            text.push_str(&format!("\nОсновная валюта — {base}."));
        }
        if !matches!(f, Unit | Activation | Group | Parent) {
            next = Some(cb("text"));
        }
        let opts = options(f, &groups);
        for (v, label) in opts.iter().skip(offset).take(8) {
            kb.push(line(label, &cb(&format!("pick:{v}"))));
        }
        if offset > 0 {
            kb.push(line(
                "◀️",
                &cb(&format!("page:{}", offset.saturating_sub(8))),
            ));
        }
        if offset + 8 < opts.len() {
            kb.push(line("▶️", &cb(&format!("page:{}", offset + 8))));
        }
    } else {
        text.push_str("\n\nПроверьте данные перед сохранением.");
        kb.push(line("✅ Сохранить", &cb("save")));
    }
    let mut nav = vec![];
    if a.len() > usize::from(auto) {
        nav.push(btn("⬅️ Назад", &cb("back")));
    }
    nav.push(btn("❌ Отмена", &form.back));
    kb.push(nav);
    remember(app, chat, json!({"next":next,"form":form})).await;
    Ok(page(&text, kb))
}
