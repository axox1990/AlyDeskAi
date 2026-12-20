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
            let before = work.capture(work.capture_request.clone()).await?;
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

pub(super) fn parse(text: &str) -> Option<Update> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if let Some(update) = parse_write_cell(text) {
        return Some(update);
    }
    if text.chars().count() > 80 {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    if [" and ", " then ", "然后", "接着", "并且", ";", "，", ","]
        .iter()
        .any(|connector| lower.contains(connector))
    {
        return None;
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
fn parse_write_cell(text: &str) -> Option<Update> {
    let (value, cell) = [" في الخلية ", " فى الخلية ", " في خلية ", " فى خلية "]
        .iter()
        .find_map(|sep| text.split_once(sep))
        .and_then(|(head, cell)| {
            head.trim()
                .strip_prefix("اكتب ")
                .map(|value| (value.trim(), cell.trim()))
        })
        .or_else(|| {
            let lower = text.to_ascii_lowercase();
            let pos = lower.find(" in cell ")?;
            let value = text[..pos].trim().strip_prefix("write ").or_else(|| {
                text[..pos]
                    .trim()
                    .get(6..)
                    .filter(|_| lower.starts_with("write "))
            })?;
            Some((value.trim(), text[pos + 9..].trim()))
        })?;
    let cell = cell.trim().strip_prefix("رقم ").unwrap_or(cell.trim());
    let cell = cell.trim_end_matches(['.', '!', '。']);
    let (letters, digits) = cell.split_at(cell.find(|c: char| c.is_ascii_digit())?);
    if value.is_empty()
        || value.chars().count() > 60
        || letters.is_empty()
        || letters.len() > 3
        || !letters.bytes().all(|b| b.is_ascii_alphabetic())
        || digits.is_empty()
        || digits.len() > 7
        || !digits.bytes().all(|b| b.is_ascii_digit())
        || digits.starts_with('0')
    {
        return None;
    }
    let cell = format!("{}{}", letters.to_ascii_uppercase(), digits);
    Some(Update::SemanticAction {
        intent: "write_cell".into(),
        target: format!("{cell}\t{value}"),
        expected_effect: format!("Write {value} in cell {cell}"),
    })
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
}
