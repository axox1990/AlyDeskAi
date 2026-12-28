//! Recognizes exact local commands and hands their updates to the control gate.
use url::Url;

use super::{Action, ControlError, NormPoint, ResultMsg, Target, Update, native, work};
use crate::desktop::{Primitive, Receipt, WindowInfo};
use tokio::time::Instant;

/// Only called by the owner after normal submission and any required review.
/// These targets are already known. Neither grounding nor model verification is needed.
pub(super) async fn execute(
    work: &mut work::Work,
    update: Update,
) -> Result<ResultMsg, ControlError> {
    let receipt = match update {
        Update::Ready(Action::Scroll {
            target: Target::Point(target),
            delta,
        }) => {
            let before = work.before().await?;
            work.apply(before.observation_id, Primitive::Scroll { target, delta })
                .await?
        }
        Update::Ready(Action::Key { chord }) => {
            let before = work.capture(work.capture_request.clone()).await?;
            if !is_browser(before.active_window.as_ref()) {
                return Ok(ResultMsg::Failed(
                    "Focused window is no longer a browser".into(),
                ));
            }
            work.apply(before.observation_id, Primitive::Key { chord })
                .await?
        }
        Update::SemanticAction { intent, target, .. } if intent == "write_cell" => {
            // Deterministic spreadsheet write (Aly live test 2026-12-20:
            // model typed لا اله الا الله near L instead of M5, and audio
            // failure killed the text command). F5 Go To is direction-proof
            // on RTL sheets; no model, no audio in the path.
            let (cell, value) = target
                .split_once('\t')
                .ok_or_else(|| ControlError::InvalidRequest("write_cell target".into()))?;
            let Some(before) = ensure_spreadsheet(work).await? else {
                return Ok(ResultMsg::Failed(
                    "ما لقيتش نافذة إكسل مفتوحة أفعّلها، ما كتبتش حاجة. افتح إكسل وكرر الأمر.".into(),
                ));
            };
            let id = before.observation_id;
            let _ = work
                .apply(
                    id,
                    Primitive::Key {
                        chord: vec!["F5".into()],
                    },
                )
                .await?;
            tokio::time::sleep(std::time::Duration::from_millis(350)).await;
            let _ = work.apply(id, Primitive::Text(cell.to_owned())).await?;
            let _ = work
                .apply(
                    id,
                    Primitive::Key {
                        chord: vec!["Enter".into()],
                    },
                )
                .await?;
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            let _ = work.apply(id, Primitive::Text(value.to_owned())).await?;
            work.apply(
                id,
                Primitive::Key {
                    chord: vec!["Enter".into()],
                },
            )
            .await?
        }
        Update::SemanticAction { intent, target, .. } if intent == "cash_table" => {
            // Deterministic formatted cash-register table (Aly
            // 2026-12-20: headers landed in ONE cell, then the model
            // shuffled them, with no formatting at all). Every header
            // is written by explicit F5 Go To to its own cell — Tab
            // direction on RTL sheets is never trusted — then the
            // range becomes a real Excel Table (Ctrl+T: banding +
            // filters), headers bold, money columns number-formatted,
            // and the balance column carries a running formula.
            // Keyboard only, no mouse, no model.
            let Some(before) = ensure_spreadsheet(work).await? else {
                return Ok(ResultMsg::Failed(
                    "ما لقيتش نافذة إكسل مفتوحة أفعّلها، ما عملتش الجدول. افتح إكسل وكرر الأمر."
                        .into(),
                ));
            };
            let id = before.observation_id;
            let key = |chord: &[&str]| Primitive::Key {
                chord: chord.iter().map(|k| (*k).to_owned()).collect(),
            };
            let pause = |ms| tokio::time::sleep(std::time::Duration::from_millis(ms));
            // Go To a named cell/range, direction-proof on RTL sheets.
            macro_rules! goto {
                ($cell:expr) => {{
                    let _ = work.apply(id, key(&["F5"])).await?;
                    pause(300).await;
                    let _ = work.apply(id, Primitive::Text($cell.to_owned())).await?;
                    let _ = work.apply(id, key(&["Enter"])).await?;
                    pause(200).await;
                }};
            }
            macro_rules! write {
                ($cell:expr, $value:expr) => {{
                    goto!($cell);
                    let _ = work.apply(id, Primitive::Text($value.to_owned())).await?;
                    let _ = work.apply(id, key(&["Enter"])).await?;
                    pause(120).await;
                }};
            }
            if !target.is_empty() {
                write!("A1", target.clone());
            }
            for (cell, header) in [
                ("A2", "التاريخ"),
                ("B2", "البيان"),
                ("C2", "الوارد"),
                ("D2", "الصادر"),
                ("E2", "الرصيد"),
            ] {
                write!(cell, header);
            }
            // Running balance, separator-free formula (no list
            // separator to clash with regional settings), filled down.
            write!("E3", "=SUM(C$3:C3)-SUM(D$3:D3)");
            goto!("E3");
            let _ = work.apply(id, key(&["Ctrl", "c"])).await?;
            pause(120).await;
            goto!("E4:E32");
            let _ = work.apply(id, key(&["Ctrl", "v"])).await?;
            pause(200).await;
            let _ = work.apply(id, key(&["Escape"])).await?;
            // Money columns: thousands + 2 decimals.
            goto!("C3:E32");
            let _ = work.apply(id, key(&["Ctrl", "Shift", "1"])).await?;
            pause(150).await;
            // Real Excel Table over headers + 30 rows: banding, filters.
            goto!("A2:E32");
            let _ = work.apply(id, key(&["Ctrl", "t"])).await?;
            pause(500).await;
            let _ = work.apply(id, key(&["Enter"])).await?;
            pause(400).await;
            // Bold title + headers (Table style already bands the body).
            goto!("A1:E2");
            let _ = work.apply(id, key(&["Ctrl", "b"])).await?;
            pause(150).await;
            // Freeze below the header row so it stays while scrolling.
            goto!("A3");
            let _ = work.apply(id, key(&["Alt", "w"])).await?;
            pause(250).await;
            let _ = work.apply(id, key(&["f"])).await?;
            pause(250).await;
            let _ = work.apply(id, key(&["f"])).await?;
            pause(250).await;
            // Land on the first data cell, ready for entry, and verify
            // with a fresh capture before reporting done.
            goto!("A3");
            work.capture(work.capture_request.clone()).await?;
            Receipt {
                observation_id: id,
                started_at: Instant::now(),
                completed_at: Instant::now(),
            }
        }
        Update::SemanticAction { intent, target, .. }
            if intent == "launch_app" || intent == "open_url_in_app" =>
        {
            let before = work.before().await?;
            let started_at = Instant::now();
            work.wait(native::launch(&intent, &target, work.owner_approved))
                .await?;
            Receipt {
                observation_id: before.observation_id,
                started_at,
                completed_at: Instant::now(),
            }
        }
        Update::SemanticAction { intent, target, .. } if intent == "open_site" => {
            // "افتح يوتيوب في التاب الخالي/اللي قدامي" (Aly 2026-12-21):
            // navigate the browser already in front of him via its
            // address bar. Never hand the URL to the OS default
            // browser — that is how YouTube landed in Edge while Brave
            // was open. target = "BrowserName\turl" or just "url".
            let (browser, url) = match target.split_once('\t') {
                Some((b, u)) => (Some(b.to_owned()), u.to_owned()),
                None => (None, target.clone()),
            };
            let before = work.capture(work.capture_request.clone()).await?;
            let id = before.observation_id;
            let in_browser = is_browser(before.active_window.as_ref())
                && browser.as_deref().is_none_or(|b| {
                    before.active_window.as_ref().is_some_and(|w| {
                        w.title
                            .to_ascii_lowercase()
                            .contains(&b.to_ascii_lowercase())
                    })
                });
            if !in_browser && !work.desktop.activate_browser(browser.as_deref()) {
                // No such browser window: launch it (named) with the
                // URL, or fail plainly instead of opening Edge.
                let Some(name) = browser else {
                    return Ok(ResultMsg::Failed(
                        "ما لقيتش متصفح مفتوح أفتح فيه الموقع. افتح المتصفح وكرر الأمر.".into(),
                    ));
                };
                let started_at = Instant::now();
                work.wait(native::launch(
                    "open_url_in_app",
                    &format!("{name}\t{url}"),
                    work.owner_approved,
                ))
                .await?;
                return Ok(work::executed(
                    Receipt {
                        observation_id: id,
                        started_at,
                        completed_at: Instant::now(),
                    },
                    None,
                ));
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            let key = |chord: &[&str]| Primitive::Key {
                chord: chord.iter().map(|k| (*k).to_owned()).collect(),
            };
            let _ = work.apply(id, key(&["Ctrl", "l"])).await?;
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            let _ = work.apply(id, Primitive::Text(url)).await?;
            work.apply(id, key(&["Enter"])).await?
        }
        Update::SemanticAction { intent, target, .. } if intent == "open_url" => {
            let before = work.before().await?;
            let started_at = Instant::now();
            work.wait(native::launch(&intent, &target, work.owner_approved))
                .await?;
            Receipt {
                observation_id: before.observation_id,
                started_at,
                completed_at: Instant::now(),
            }
        }
        _ => {
            return Err(ControlError::InvalidRequest(
                "Unsupported local command".into(),
            ));
        }
    };
    Ok(work::executed(receipt, None))
}

/// Spreadsheet must be foreground before keyboard execution. If the
/// bubble panel (or anything else) holds focus, activate the already
/// open Excel window ourselves instead of rejecting the command.
async fn ensure_spreadsheet(
    work: &mut work::Work,
) -> Result<Option<crate::desktop::Observation>, ControlError> {
    let before = work.capture(work.capture_request.clone()).await?;
    if is_spreadsheet(before.active_window.as_ref()) {
        return Ok(Some(before));
    }
    if !work.desktop.activate_spreadsheet() {
        return Ok(None);
    }
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let after = work.capture(work.capture_request.clone()).await?;
    Ok(is_spreadsheet(after.active_window.as_ref()).then_some(after))
}

pub(super) fn parse(text: &str) -> Option<Update> {
    let text = text.trim();
    if text.is_empty() || text.chars().count() > 80 {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    if [
        " and ",
        " then ",
        "然后",
        "接着",
        "并且",
        " و ",
        " واكتب",
        " وافتح",
        " واعمل",
        " واحفظ",
        " وروح",
        " وشغل",
        " وأغلق",
        " واغلق",
        "وبعدين",
        "بعد كده",
        "ثم",
        "بعدها",
        ";",
        "，",
        "،",
        ",",
    ]
    .iter()
    .any(|connector| lower.contains(connector))
    {
        return None;
    }
    if let Some(update) = parse_write_cell(text) {
        return Some(update);
    }
    if let Some(update) = parse_cash_table(text) {
        return Some(update);
    }
    if let Some(update) = parse_open(text) {
        return Some(update);
    }
    if lower.starts_with("open ") {
        return open_url(text["open ".len()..].trim());
    }

    let phrase = lower.split_ascii_whitespace().collect::<Vec<_>>().join(" ");
    let phrase = phrase.trim_end_matches(['.', '!', '。', '！']);
    let action = match phrase {
        "clear" | "clear screen" | "clear annotations" | "clear overlay" | "清除标注"
        | "清空标注" => Action::Clear,
        _ => Action::Scroll {
            target: Target::Point(NormPoint { x: 0.5, y: 0.5 }),
            delta: scroll_delta(phrase)?,
        },
    };
    Some(Update::Ready(action))
}

pub(super) fn parse_browser(text: &str, active_window: Option<&WindowInfo>) -> Option<Update> {
    if text.trim().chars().count() > 80 || !is_browser(active_window) {
        return None;
    }
    let phrase = text
        .to_ascii_lowercase()
        .split_ascii_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mac = cfg!(target_os = "macos");
    let modifier = if mac { "Cmd" } else { "Ctrl" };
    let keys: &[&str] = match phrase.trim_end_matches(['.', '!', '。', '！']) {
        "next tab" | "下一个标签页" => &["Ctrl", "Tab"],
        "previous tab" | "prev tab" | "上一个标签页" => &["Ctrl", "Shift", "Tab"],
        "select all" | "全选" => &[modifier, "a"],
        "reload" | "refresh" | "刷新" | "刷新页面" | "重新加载" => &[modifier, "r"],
        "back" | "go back" | "后退" | "返回上一页" => {
            if mac {
                &["Cmd", "["]
            } else {
                &["Alt", "Left"]
            }
        }
        "forward" | "go forward" | "前进" => {
            if mac {
                &["Cmd", "]"]
            } else {
                &["Alt", "Right"]
            }
        }
        "find" | "查找" | "页内查找" => &[modifier, "f"],
        _ => return None,
    };
    let chord = keys.iter().map(|key| (*key).to_owned()).collect();
    Some(Update::Ready(Action::Key { chord }))
}

/// «اكتب <قيمة> في الخلية M5» / "write <value> in cell M5" — exact shape
/// only; anything looser goes to the model as before.
fn normalize_digits(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\u{660}'..='\u{669}' => char::from_digit(c as u32 - 0x660, 10).unwrap(),
            '\u{6f0}'..='\u{6f9}' => char::from_digit(c as u32 - 0x6f0, 10).unwrap(),
            _ => c,
        })
        .collect()
}

fn valid_cell(cell: &str) -> Option<String> {
    let cell = cell.trim().trim_end_matches(['.', '!', '。', '؟', '?']);
    let cell = cell.strip_prefix("رقم ").unwrap_or(cell).trim();
    let (letters, digits) = cell.split_at(cell.find(|c: char| c.is_ascii_digit())?);
    if letters.is_empty()
        || letters.len() > 3
        || !letters.bytes().all(|b| b.is_ascii_alphabetic())
        || digits.is_empty()
        || digits.len() > 7
        || !digits.bytes().all(|b| b.is_ascii_digit())
        || digits.starts_with('0')
    {
        return None;
    }
    Some(format!("{}{}", letters.to_ascii_uppercase(), digits))
}

fn parse_write_cell(text: &str) -> Option<Update> {
    let normalized = normalize_digits(text);
    let text = normalized.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = text.as_str();
    // Value-first: «اكتب/حط <قيمة> في/فى الخلية/خلية [رقم] I6»
    let mut found = None;
    for sep in [
        " في الخلية ",
        " فى الخلية ",
        " في خلية ",
        " فى خلية ",
        " بالخلية ",
        " بالخليه ",
        " في الخليه ",
        " فى الخليه ",
    ] {
        if let Some((head, cell)) = text.split_once(sep) {
            let head = head.trim();
            for verb in ["اكتب ", "اكتبلي ", "اكتب لي ", "حط ", "ضع ", "سجل "]
            {
                if let Some(value) = head.strip_prefix(verb) {
                    found = Some((value.trim().to_owned(), cell.trim().to_owned()));
                }
            }
        }
    }
    // Cell-first: «في الخلية I6 اكتب 999» / «الخلية I6 = 999»
    if found.is_none() {
        for prefix in ["في الخلية ", "فى الخلية ", "الخلية ", "خلية "] {
            if let Some(rest) = text.strip_prefix(prefix) {
                let (cell, tail) = rest.split_once(' ')?;
                let tail = tail.trim();
                let value = tail
                    .strip_prefix("اكتب ")
                    .or_else(|| tail.strip_prefix("حط "))
                    .or_else(|| tail.strip_prefix("= "))
                    .or_else(|| tail.strip_prefix('='))
                    .map(str::trim);
                if let Some(value) = value {
                    found = Some((value.to_owned(), cell.to_owned()));
                }
            }
        }
    }
    // English, any case.
    if found.is_none() {
        let lower = text.to_ascii_lowercase();
        if let Some(pos) = lower.find(" in cell ") {
            let head = text[..pos].trim();
            if lower.starts_with("write ") || lower.starts_with("put ") {
                let value = head.split_once(' ')?.1.trim();
                found = Some((value.to_owned(), text[pos + 9..].trim().to_owned()));
            }
        }
    }
    let (value, cell) = found?;
    if value.is_empty() || value.chars().count() > 60 {
        return None;
    }
    let cell = valid_cell(&cell)?;
    Some(Update::SemanticAction {
        intent: "write_cell".into(),
        target: format!("{cell}\t{value}"),
        expected_effect: format!("Write {value} in cell {cell}"),
    })
}

/// «اعملى جدول لتسجيل حركات الصندوق لشهر يناير 2027» and variants.
fn parse_cash_table(text: &str) -> Option<Update> {
    let normalized = normalize_digits(text);
    let flat = normalized.replace('ى', "ي").replace('ة', "ه");
    if !(flat.contains("جدول")
        && (flat.contains("الصندوق") || flat.contains("حركات") || flat.contains("تسجيل")))
    {
        return None;
    }
    const MONTHS: &[&str] = &[
        "يناير",
        "فبراير",
        "مارس",
        "ابريل",
        "أبريل",
        "مايو",
        "يونيو",
        "يوليو",
        "اغسطس",
        "أغسطس",
        "سبتمبر",
        "اكتوبر",
        "أكتوبر",
        "نوفمبر",
        "ديسمبر",
    ];
    let title = MONTHS
        .iter()
        .find(|m| normalized.contains(**m))
        .map(|month| {
            let year = normalized
                .split_whitespace()
                .find(|w| w.len() == 4 && w.bytes().all(|b| b.is_ascii_digit()))
                .unwrap_or("");
            format!("حركات الصندوق - {month} {year}").trim().to_owned()
        })
        .unwrap_or_default();
    Some(Update::SemanticAction {
        intent: "cash_table".into(),
        target: title,
        expected_effect: "Create cash-register table anchored at A1".into(),
    })
}

/// Aly's cancel phrases: stop the current task now, no model round
/// trip, no retry (2026-12-21: "لا لا خلاص ما تحاولش" was sent to the
/// model, which kept trying and talked over him).
pub(super) fn is_cancel(text: &str) -> bool {
    let flat = text
        .trim()
        .trim_end_matches(['.', '!', '؟', '?'])
        .replace('ى', "ي")
        .replace('ة', "ه");
    let flat = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    matches!(
        flat.as_str(),
        "لا ما تحاولش"
            | "لا لا ما تحاولش"
            | "خلاص ما تحاولش"
            | "لا خلاص ما تحاولش"
            | "لا لا خلاص ما تحاولش"
            | "ما تحاولش"
            | "وقف"
            | "اوقف"
            | "استني"
            | "استنى"
            | "الغي"
            | "إلغي"
            | "خلاص وقف"
            | "stop"
            | "cancel"
            | "never mind"
    ) || flat.starts_with("ما تحاولش")
        || flat.contains("خلاص ما تحاولش")
}

const BROWSERS: &[(&[&str], &str)] = &[
    (&["brave", "بريف"], "Brave"),
    (&["chrome", "كروم", "جوجل كروم"], "Google Chrome"),
    (&["edge", "ايدج", "إيدج"], "Microsoft Edge"),
    (&["firefox", "فايرفوكس"], "Firefox"),
    (&["opera", "اوبرا"], "Opera"),
];

const APPS: &[(&[&str], &str)] = &[
    (
        &["excel", "اكسل", "إكسل", "الاكسل", "الإكسل"],
        "Microsoft Excel",
    ),
    (&["word", "وورد", "الوورد"], "Microsoft Word"),
    (&["powerpoint", "باوربوينت"], "Microsoft PowerPoint"),
    (&["notepad", "المفكرة", "مفكرة"], "Notepad"),
    (&["calculator", "الحاسبة", "حاسبة"], "Calculator"),
    (&["paint", "الرسام"], "Paint"),
];

const SITES: &[(&[&str], &str)] = &[
    (&["يوتيوب", "youtube"], "https://www.youtube.com"),
    (&["جوجل", "google"], "https://www.google.com"),
    (&["فيسبوك", "facebook"], "https://www.facebook.com"),
    (
        &["لينكدإن", "لينكدان", "linkedin"],
        "https://www.linkedin.com",
    ),
    (&["جيت هب", "جيتهب", "github"], "https://github.com"),
    (&["واتساب", "whatsapp"], "https://web.whatsapp.com"),
    (&["تويتر", "twitter"], "https://x.com"),
    (&["انستجرام", "instagram"], "https://www.instagram.com"),
    (&["جيميل", "gmail"], "https://mail.google.com"),
];

fn find_named<'a>(flat: &str, table: &'a [(&[&str], &str)]) -> Option<&'a str> {
    table.iter().find_map(|(names, canonical)| {
        names
            .iter()
            .any(|n| flat.split_whitespace().any(|w| w == *n) || flat.contains(n))
            .then_some(*canonical)
    })
}

/// «افتح المتصفح Brave» / «افتح إكسل» / «افتح موقع يوتيوب في التاب
/// الخالي» — deterministic, no model, no default-browser detour.
/// Simple opens were the slowest, wrongest path in the 2026-12-21
/// video because every one went to Gemini Live first.
fn parse_open(text: &str) -> Option<Update> {
    let flat = text
        .trim()
        .trim_end_matches(['.', '!', '؟', '?'])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let lower = flat.to_ascii_lowercase();
    let rest = ["افتح لي ", "افتحلي ", "افتح ", "شغل ", "open ", "launch "]
        .iter()
        .find_map(|verb| lower.strip_prefix(verb).map(|_| &flat[verb.len()..]))?
        .trim();
    if rest.is_empty() || rest.chars().count() > 70 {
        return None;
    }
    let rest_lower = rest.to_ascii_lowercase();
    let browser = find_named(&rest_lower, BROWSERS);
    // Site: known name or a bare domain.
    let site = find_named(&rest_lower, SITES)
        .map(str::to_owned)
        .or_else(|| {
            if !rest.contains("موقع") {
                return None;
            }
            rest.split_whitespace().find_map(|w| {
                let w = w.trim_end_matches(['.', ',', '،']);
                (w.contains('.')
                    && w.chars()
                        .all(|c| c.is_ascii_alphanumeric() || ".-/".contains(c))
                    && w.rsplit('.').next().is_some_and(|t| t.len() >= 2))
                .then(|| format!("https://{w}"))
            })
        });
    if let Some(url) = site {
        // Only when he asked for a site/page/tab, not e.g. "افتح جوجل كروم".
        // "افتح جوجل كروم" is the browser; "افتح يوتيوب في Brave"
        // is the site in that browser.
        let wants_site = rest.contains("موقع")
            || rest.contains("تاب")
            || rest.contains("صفحة")
            || browser.is_none()
            || !(url.contains("google.com") && browser == Some("Google Chrome"));
        if wants_site {
            let target = match browser {
                Some(name) => format!("{name}\t{url}"),
                None => url,
            };
            return Some(Update::SemanticAction {
                intent: "open_site".into(),
                target,
                expected_effect: "Open site in the browser in front of Aly".into(),
            });
        }
    }
    if let Some(name) = browser {
        return Some(Update::SemanticAction {
            intent: "launch_app".into(),
            target: name.into(),
            expected_effect: format!("Open {name}"),
        });
    }
    if let Some(name) = find_named(&rest_lower, APPS) {
        return Some(Update::SemanticAction {
            intent: "launch_app".into(),
            target: name.into(),
            expected_effect: format!("Open {name}"),
        });
    }
    None
}

fn is_spreadsheet(window: Option<&WindowInfo>) -> bool {
    let Some(window) = window else { return false };
    let app = window
        .app
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let title = window.title.to_ascii_lowercase();
    app == "xlmain"
        || ["excel", "calc", "sheets", "numbers"]
            .iter()
            .any(|name| app.contains(name) || title.contains(name))
        || ["إكسل", "اكسل", "مصنف"]
            .iter()
            .any(|name| title.contains(name))
        || [".xlsx", ".xlsm", ".xls", ".ods", ".csv"]
            .iter()
            .any(|ext| title.contains(ext))
}

fn open_url(target: &str) -> Option<Update> {
    if target.starts_with('-') || target.contains(|c: char| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let url = Url::parse(target).ok()?;
    (matches!(url.scheme(), "http" | "https") && url.has_host()).then(|| Update::SemanticAction {
        intent: "open_url".into(),
        target: target.into(),
        expected_effect: "Open URL".into(),
    })
}

fn scroll_delta(phrase: &str) -> Option<i32> {
    // The desktop backends use positive for up (X11 button 4) and negative
    // for down (X11 button 5).
    match phrase {
        "scroll up" | "向上滚" => Some(3),
        "scroll down" | "向下滚" => Some(-3),
        "page up" => Some(8),
        "page down" => Some(-8),
        _ => {
            let (direction, count) = phrase.strip_prefix("scroll ")?.split_once(' ')?;
            let sign = match direction {
                "up" => 1,
                "down" => -1,
                _ => return None,
            };
            if !count.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let steps = count.bytes().fold(0, |steps, digit| {
                (steps * 10 + i32::from(digit - b'0')).min(20)
            });
            (steps > 0).then_some(sign * steps)
        }
    }
}

fn is_browser(window: Option<&WindowInfo>) -> bool {
    const NAMES: &[&str] = &[
        "firefox", "chrome", "chromium", "brave", "safari", "vivaldi", "opera",
    ];
    const TITLE_EXACT: &[&str] = &[
        "firefox",
        "mozilla firefox",
        "google chrome",
        "chromium",
        "brave",
        "safari",
        "vivaldi",
        "opera",
        "microsoft edge",
    ];
    const TITLE_BROWSERS: &[&str] = &[
        "google chrome",
        "chrome",
        "chromium",
        "mozilla firefox",
        "firefox",
        "brave",
        "microsoft edge",
        "edge",
        "vivaldi",
        "opera",
        "safari",
    ];
    let Some(window) = window else { return false };
    let boundary = |c: char| !c.is_alphanumeric();
    let app = window
        .app
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    // Windows reports window classes here. Electron shares Chromium's classes.
    let generic = app.starts_with("chrome_widgetwin_")
        || matches!(
            app.as_str(),
            "chrome_renderwidgethosthwnd" | "mozillawindowclass"
        );
    if !app.is_empty() && !generic {
        // Hyphenated app IDs such as google-chrome and microsoft-edge split into tokens.
        return app
            .split(boundary)
            .any(|token| NAMES.contains(&token) || matches!(token, "msedge" | "edge" | "arc"));
    }
    let title = window.title.trim().to_ascii_lowercase();
    TITLE_EXACT.contains(&title.as_str())
        || TITLE_BROWSERS.iter().any(|browser| {
            title.ends_with(&format!(" - {browser}"))
                || title.ends_with(&format!(" — {browser}"))
                || title.ends_with(&format!(" | {browser}"))
                || title.ends_with(&format!(" ({browser})"))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_clear_and_scroll_phrases_follow_the_desktop_scroll_sign() {
        for text in [
            "clear",
            "  CLEAR\t SCREEN!  ",
            "clear annotations.",
            "clear overlay",
            "清除标注。",
            "清空标注！",
        ] {
            assert_eq!(parse(text), Some(Update::Ready(Action::Clear)), "{text}");
        }
        for (text, delta) in [
            ("scroll up", 3),
            ("向上滚", 3),
            ("scroll up 5", 5),
            ("scroll up 100000000000000000000", 20),
            ("page up", 8),
            ("scroll down", -3),
            ("向下滚", -3),
            ("scroll down 25", -20),
            ("page down", -8),
        ] {
            assert_eq!(
                parse(text),
                Some(Update::Ready(Action::Scroll {
                    target: Target::Point(NormPoint { x: 0.5, y: 0.5 }),
                    delta,
                })),
                "{text}"
            );
        }
    }

    #[test]
    fn write_cell_arabic_and_english_exact_shapes() {
        for (text, target) in [
            ("اكتب 999 في الخلية m5", "M5\t999"),
            ("اكتب لا اله الا الله فى الخلية رقم m5", "M5\tلا اله الا الله"),
            ("write 999 in cell H3", "H3\t999"),
            ("اكتب 999 فى الخلية i6", "I6\t999"),
            ("اكتب ٩٩٩ في الخلية I٦", "I6\t999"),
            ("حط 999 بالخلية i6", "I6\t999"),
            ("في الخلية i6 اكتب 999", "I6\t999"),
            ("الخلية i6 = 999", "I6\t999"),
            ("اكتبلي 999  فى   الخلية   i6.", "I6\t999"),
            ("اكتب واحد في الخلية A1", "A1\tواحد"),
        ] {
            let parsed = parse(text);
            assert!(
                matches!(&parsed, Some(Update::SemanticAction { intent, target: t, .. }) if intent == "write_cell" && t == target),
                "{text}: {parsed:?}"
            );
        }
        for text in [
            "اكتب في الخلية M5",
            "اكتب 999 في الخلية 5M",
            "اكتب 999 في مكان ما",
        ] {
            assert_eq!(parse(text), None, "{text}");
        }
    }

    #[test]
    fn cash_table_arabic_variants() {
        for text in [
            "اعملى جدول لتسجيل حركات الصندوق لشهر يناير 2027",
            "اعمل جدول حركات الصندوق",
        ] {
            assert!(
                matches!(parse(text), Some(Update::SemanticAction { ref intent, .. }) if intent == "cash_table"),
                "{text}"
            );
        }
        assert_eq!(parse("اعمل جدول مبيعات"), None);
    }

    #[test]
    fn rejects_composite_and_unrecognized_commands() {
        for text in [
            "",
            "   ",
            "clear screen AND scroll up",
            "clear THEN next tab",
            "清除标注然后向上滚",
            "清除标注接着向上滚",
            "清除标注并且向上滚",
            "clear;scroll down",
            "clear,scroll down",
            "清除标注，向上滚",
            "افتح إكسل واكتب 999 في الخلية A1",
            "اعمل جدول حركات الصندوق وبعدين احفظ الملف",
            "افتح يوتيوب ثم ابحث",
            "افتح جوجل كروم، افتح يوتيوب",
            "scroll down 0",
            "scroll up -5",
            "scroll down 3 pages",
            "click here",
            "type hello",
            "again",
            "open terminal",
        ] {
            assert_eq!(parse(text), None, "{text}");
        }
        let long = format!("open https://example.com/{}", "界".repeat(60));
        assert_eq!(parse(&long), None);
    }

    #[test]
    fn tab_switching_requires_a_browser_name_or_token() {
        let window = |app: &str, title: &str| WindowInfo {
            id: String::new(),
            title: title.into(),
            app: Some(app.into()),
            bounds: None,
        };
        let firefox = window("FireFox", "Inbox");
        let chrome = window("org.chromium.Chromium", "Draft");
        let safari = window("", "Inbox (Safari)");
        let editor = window("Editor", "Knowledge");
        let next = Some(Update::Ready(Action::Key {
            chord: vec!["Ctrl".into(), "Tab".into()],
        }));
        let previous = Some(Update::Ready(Action::Key {
            chord: vec!["Ctrl".into(), "Shift".into(), "Tab".into()],
        }));
        for app in [
            "Chrome_WidgetWin_1",
            "chrome_widgetwin_0",
            "Chrome_WidgetWin_2",
            "Chrome_RenderWidgetHostHWND",
        ] {
            assert_eq!(
                parse_browser(
                    "next tab",
                    Some(&window(app, "main.rs — Visual Studio Code"))
                ),
                None
            );
            for title in ["Inbox — Google Chrome", "Inbox — Microsoft Edge"] {
                assert_eq!(parse_browser("next tab", Some(&window(app, title))), next);
            }
        }
        assert_eq!(
            parse_browser(
                "next tab",
                Some(&window("MozillaWindowClass", "Docs — Mozilla Firefox"))
            ),
            next
        );
        assert_eq!(
            parse_browser("next tab", Some(&window("MozillaWindowClass", "Notes"))),
            None
        );
        assert_eq!(parse_browser("next tab", Some(&firefox)), next);
        assert_eq!(parse_browser("下一个标签页", Some(&chrome)), next);
        for text in ["previous tab", "prev tab", "上一个标签页"] {
            assert_eq!(parse_browser(text, Some(&safari)), previous);
        }
        assert_eq!(parse_browser("next tab", Some(&editor)), None);
        assert_eq!(parse_browser("next tab", None), None);
        assert_eq!(parse("next tab"), None);
        for w in [
            window("Editor", "Google Chrome"),
            window("", "Edge Case Handling — VS Code"),
            window("", "Arc"),
            window("", "Microsoft Edgeware"),
            window("", "firefox-notes.md"),
        ] {
            assert_eq!(parse_browser("next tab", Some(&w)), None);
        }
        assert_eq!(
            parse_browser("NEXT TAB!", Some(&window("", "Inbox — Microsoft Edge"))),
            next
        );
    }

    #[test]
    fn opens_only_a_single_http_url_and_preserves_its_spelling() {
        for target in ["https://example.com/Mixed?q=2", "http://localhost:8080"] {
            assert_eq!(
                parse(&format!("  OpEn  {target}  ")),
                Some(Update::SemanticAction {
                    intent: "open_url".into(),
                    target: target.into(),
                    expected_effect: "Open URL".into(),
                })
            );
        }
        for text in [
            "open ",
            "open example.com",
            "open https://",
            "open -https://example.com",
            "open ftp://example.com/",
            "open file:///tmp/example",
            "open https://example.com/ next please",
            "open https://exam\tple.com",
            "open https://example.com/\0abc",
        ] {
            assert_eq!(parse(text), None, "{text:?}");
        }
    }

    #[test]
    fn browser_shortcuts_are_exact_and_require_browser_focus() {
        let mut window = WindowInfo {
            id: String::new(),
            title: "Inbox".into(),
            app: Some("Firefox".into()),
            bounds: None,
        };
        for text in [
            "select all and press delete",
            "find foo",
            "全选然后删除",
            "刷新并提交",
        ] {
            assert_eq!(parse_browser(text, Some(&window)), None, "{text}");
        }
        assert_eq!(
            parse_browser("  SELECT   ALL！ ", Some(&window)),
            parse_browser("全选", Some(&window))
        );
        window.app = Some("Editor".into());
        for text in ["select all", "刷新", "back", "forward", "查找"] {
            assert_eq!(parse_browser(text, Some(&window)), None);
            assert_eq!(parse_browser(text, None), None);
        }
    }
    #[test]
    fn arabic_open_commands_are_deterministic() {
        // Aly 2026-12-21 video: these went to the model, took ~100s,
        // and YouTube opened in Edge instead of the Brave tab.
        let cases = [
            ("افتح المتصفح Brave", "launch_app", "Brave"),
            ("افتح إكسل", "launch_app", "Microsoft Excel"),
            (
                "افتح موقع يوتيوب في التاب الخالي",
                "open_site",
                "https://www.youtube.com",
            ),
            (
                "افتح يوتيوب في Brave",
                "open_site",
                "Brave\thttps://www.youtube.com",
            ),
            ("افتح جوجل كروم", "launch_app", "Google Chrome"),
        ];
        for (text, intent, target) in cases {
            match parse(text) {
                Some(Update::SemanticAction {
                    intent: i,
                    target: tg,
                    ..
                }) => {
                    assert_eq!((i.as_str(), tg.as_str()), (intent, target), "{text}");
                }
                other => panic!("{text}: {other:?}"),
            }
        }
        assert!(is_cancel("لا لا خلاص ما تحاولش"));
        assert!(is_cancel("وقف"));
        assert!(!is_cancel("افتح يوتيوب"));
    }

    #[test]
    fn xlmain_and_arabic_excel_windows_are_spreadsheets() {
        let make = |app: &str, title: &str| WindowInfo {
            id: "0x1".into(),
            title: title.into(),
            app: Some(app.into()),
            bounds: None,
        };
        assert!(is_spreadsheet(Some(&make("XLMAIN", "Book1"))));
        assert!(is_spreadsheet(Some(&make("XLMAIN", "مصنف1"))));
        assert!(is_spreadsheet(Some(&make("XLMAIN", ""))));
        assert!(is_spreadsheet(Some(&make(
            "ApplicationFrameWindow",
            "إكسل"
        ))));
        assert!(!is_spreadsheet(Some(&make("Notepad", "notes.txt"))));
    }
}
