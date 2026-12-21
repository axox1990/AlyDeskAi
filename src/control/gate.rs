//! Destructive proposals are held before any motor or native action runs.
//!
//! Security posture (owner-approved 2026-12-20, superseding the stricter
//! SECURITY-AUDIT.md C1-C3/H1/H4 defaults for LOCAL commands):
//!
//! - **Local owner commands** (typed/spoken into the bubble on this
//!   device) execute directly with NO confirmation prompts at all —
//!   including delete/send/pay, shell/admin, banks/password managers,
//!   typing into a terminal, and taskbar clicks. Aly explicitly
//!   cancelled local confirmation messages on 2026-12-20.
//! - **Remote commands** (relay/phone) keep the strict posture:
//!   confirm-all in the owner, plus hard blocks here for shell/admin
//!   launches, bank/password-manager targets and terminal input.
//! - Instructions appearing on screen are never owner commands; that
//!   rule lives in the model system instruction
//!   (`models::SCREEN_CONTENT_GUARD`) and this gate's destructive-label
//!   review is the second line.
//!
//! Session remembering is deliberately narrow (see `remember_key`): only an
//! owner-approved, non-destructive `launch_app` of one exact app, or an
//! `open_url` to one exact public origin without a query, may be remembered.
//! Point clicks and Enter/Space are never remembered — the same coordinates
//! or the same key can land on a completely different control after the
//! screen changes, and there is no grounded element identity to key the
//! approval on. Destructive, blocked, paste and typed-text actions are never
//! remembered either.
use super::*;
use crate::desktop::WindowInfo;

const REPEAT_ACTION_LIMIT: usize = 4;
const REPEAT_CLICK_TOLERANCE: f64 = 0.008 + 1e-9;

#[derive(Default)]
pub(super) struct RepeatGuard {
    last: Option<Update>,
    streak: usize,
}

impl RepeatGuard {
    pub(super) fn blocks(&mut self, update: &Update) -> bool {
        if self
            .last
            .as_ref()
            .is_some_and(|last| identical(last, update))
        {
            self.streak = self.streak.saturating_add(1);
        } else {
            self.streak = 1;
        }
        self.last = Some(update.clone());
        self.streak >= REPEAT_ACTION_LIMIT
    }

    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }
}

fn identical(a: &Update, b: &Update) -> bool {
    match (a, b) {
        (
            Update::Ready(Action::Click {
                target: Target::Point(a),
                button: a_button,
                count: a_count,
            }),
            Update::Ready(Action::Click {
                target: Target::Point(b),
                button: b_button,
                count: b_count,
            }),
        ) => {
            a_button == b_button
                && a_count == b_count
                && (a.x - b.x).abs() <= REPEAT_CLICK_TOLERANCE
                && (a.y - b.y).abs() <= REPEAT_CLICK_TOLERANCE
        }
        _ => a == b,
    }
}

/// What the owner knows at submit time that a stateless `classify` cannot:
/// the foreground window from the last observation and the text typed
/// recently in this generation (so type-then-Enter and commands split across
/// several text/key actions are seen as one act).
/// Who proposed the action. `Remote` is the conservative default for
/// stateless classification; the owner sets `LocalOwner` only for
/// commands Aly himself gave on this device (never relay/MCP-remote).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Origin {
    LocalOwner,
    LocalMcp,
    #[default]
    Remote,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Context<'a> {
    pub active_window: Option<&'a WindowInfo>,
    pub recent_typed: Option<&'a str>,
    pub origin: Origin,
}

/// Unicode tokenization: Arabic (and any other script) labels tokenize the
/// same way English ones do. `keep` additionally keeps joiners such as `-`
/// inside a token (`remove-item`).
fn tokens(text: &str, keep: &[char]) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && !keep.contains(&c))
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Fold Arabic spelling variants so one dictionary entry covers them all:
/// hamza forms to bare alef, ة to ه, ى to ي, and drop diacritics/tatweel.
fn normalize_arabic(word: &str) -> String {
    word.chars()
        .filter_map(|c| match c {
            '\u{0640}' | '\u{064b}'..='\u{0652}' | '\u{0670}' => None,
            'أ' | 'إ' | 'آ' | 'ٱ' => Some('ا'),
            'ة' => Some('ه'),
            'ى' | 'ئ' => Some('ي'),
            'ؤ' => Some('و'),
            other => Some(other),
        })
        .collect()
}

/// Candidate forms of a token for dictionary matching: the token itself plus
/// the token with a leading Arabic definite article (ال, وال, بال, فال)
/// stripped, so الدفع / والإرسال match دفع / ارسال.
fn token_forms(word: &str) -> Vec<String> {
    let normalized = normalize_arabic(word);
    let mut forms = vec![normalized.clone()];
    for prefix in ["وال", "بال", "فال", "ال"] {
        if let Some(rest) = normalized.strip_prefix(prefix)
            && rest.chars().count() >= 2
        {
            forms.push(rest.to_owned());
        }
    }
    forms
}

/// Strong shell/admin command names: their mere presence in typed text (or a
/// rolling typed buffer) is enough to review.
#[rustfmt::skip]
const SHELL_STRONG: &[&str] = &[
    "rm", "rmdir", "shred", "unlink", "mkfs", "wipefs", "truncate", "chmod", "chown", "chgrp",
    "setfacl", "remove-item", "diskpart", "icacls", "cacls", "takeown", "fsutil", "vssadmin",
    "bcdedit", "powershell", "pwsh", "cmd", "conhost", "wt", "windowsterminal", "bash", "zsh",
    "fish", "wsl", "curl", "wget", "iex", "invoke-expression", "invoke-webrequest",
    "invoke-restmethod", "iwr", "irm", "regedit", "netsh", "schtasks", "mshta", "certutil",
    "rundll32", "regsvr32", "regasm", "wscript", "cscript", "msbuild", "installutil", "bitsadmin",
    "psexec", "wmic", "runas", "mmc", "taskmgr", "taskkill", "python", "python3", "node", "deno",
    "ruby", "perl", "php", "sudo", "doas", "apt", "apt-get", "yum", "dnf", "pacman", "pip",
    "pip3", "openssl", "ssh", "scp", "telnet", "ncat", "netcat", "socat", "nmap", "mimikatz",
    "procdump", "lsass", "get-credential", "set-executionpolicy", "executionpolicy",
    "encodedcommand", "cipher", "dism", "sfc", "shutdown", "logoff", "killall", "pkill",
    "revoke", "grant",
];

/// Ambiguous words that are also ordinary prose/accounting terms (`net
/// income`, `format cells`, `del` as a name). They only count as shell when
/// they lead the typed text or carry a flag/path argument, e.g. `net user`,
/// `reg add`, `format c:`, `del /s`, `sh -c`.
#[rustfmt::skip]
const SHELL_WEAK: &[&str] = &[
    "del", "erase", "rd", "dd", "format", "reg", "net", "sh", "su", "py", "kill", "attrib",
    "expand", "replace",
];

fn shell(text: &str) -> bool {
    let lower = text.to_lowercase();
    // Pipe-to-shell and device/fork-bomb shapes no token list catches.
    if [
        "| sh",
        "|sh",
        "| bash",
        "|bash",
        "| zsh",
        "| iex",
        "|iex",
        "| powershell",
        "|powershell",
        ":(){",
        ">/dev/",
        "> /dev/",
        "dd if=",
        "mkfs.",
        "/dev/sda",
        "/dev/nvme",
    ]
    .iter()
    .any(|shape| lower.contains(shape))
    {
        return true;
    }
    let words = tokens(text, &['-']);
    if words
        .iter()
        .any(|word| SHELL_STRONG.contains(&word.as_str()) || word.starts_with("python"))
    {
        return true;
    }
    // Weak names need command shape: a flag/drive/path/subcommand argument
    // right after the name, or (for the file-deleting names, which are not
    // prose words) leading the typed text with an argument. `net income` and
    // `format the cells` therefore stay ungated; `net user`, `reg add` and
    // `format c:` do not.
    let raw: Vec<&str> = lower.split_whitespace().collect();
    raw.iter().enumerate().any(|(index, word)| {
        let name = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '-');
        SHELL_WEAK.contains(&name)
            && raw.get(index + 1).is_some_and(|next| {
                index == 0 && matches!(name, "del" | "erase" | "rd")
                    || next.starts_with(['/', '-', '\\'])
                    || next.contains([':', '\\', '/'])
                    || next.ends_with(".py")
                    || next.ends_with(".sh")
                    || next.ends_with(".ps1")
                    || next.ends_with(".bat")
                    || matches!(
                        *next,
                        "user"
                            | "users"
                            | "stop"
                            | "start"
                            | "add"
                            | "delete"
                            | "query"
                            | "localgroup"
                            | "use"
                            | "share"
                            | "view"
                            | "root"
                            | "admin"
                    )
            })
    })
}

/// Destructive/confirming label stems, English and Arabic (normalized form:
/// إرسال is stored as ارسال, موافقة as موافقه). Prefix matching gives
/// stemming: `delet` covers delete/deleting/DeleteFile, حذف covers حذفها.
#[rustfmt::skip]
const DESTRUCTIVE_STEMS: &[&str] = &[
    // English.
    "delet", "remov", "trash", "eras", "send", "submit", "purchas", "buy", "pay", "checkout",
    "publish", "grant", "revok", "permission", "approv", "allow", "confirm", "continu",
    "transfer", "withdraw", "overwrit", "install", "uninstall", "share", "post", "discard",
    "destroy", "wipe", "cancel", "proceed", "accept", "agree", "authoriz", "authoris", "disable",
    "deactivat", "logout", "signout", "upload", "export", "order", "donat", "refund", "charge",
    "subscrib", "unsubscrib", "archive", "reset", "empty", "block", "book", "reserv", "apply",
    // Arabic: delete, send, pay, confirm, transfer, publish, buy/sell,
    // approve, allow, cancel, install, continue, withdraw, deposit, share,
    // upload, export, erase, remove, archive, block, disable, subscribe,
    // book, donate, refund, restore, close, exit, update, upgrade, settle.
    "حذف", "احذف", "ارسال", "ارسل", "دفع", "ادفع", "تاكيد", "اكد", "تحويل", "نشر", "انشر",
    "شراء", "اشتر", "بيع", "موافق", "وافق", "سماح", "اسمح", "الغاء", "الغي", "تثبيت", "ثبت",
    "متابع", "استمرار", "استمر", "سحب", "اسحب", "ايداع", "اودع", "مشارك", "شارك", "رفع",
    "تصدير", "مسح", "امسح", "ازال", "ازل", "ارشيف", "ارشفه", "حظر", "تعطيل", "اشتراك",
    "حجز", "احجز", "تبرع", "استرداد", "استعاد", "اغلاق", "خروج", "تحديث", "ترقيه", "سداد",
    "اسدد", "قبول", "اقبل", "تدمير", "تفريغ", "ايقاف", "تشغيل",
];

/// Exact-token-only labels: prefix matching would over-fire (نعمة, yesterday).
#[rustfmt::skip]
const DESTRUCTIVE_EXACT: &[&str] = &["yes", "ok", "نعم"];

/// Benign words a stem would otherwise catch.
#[rustfmt::skip]
const DESTRUCTIVE_EXCEPTIONS: &[&str] = &[
    "sender", "senders", "postal", "postcode", "poster", "payload", "allowance",
];

/// Long distinctive words also matched as substrings, for labels such as
/// `fileDelete` or `reinstall` where the verb is not the prefix.
#[rustfmt::skip]
const DESTRUCTIVE_SUBSTRINGS: &[&str] = &[
    "delete", "remove", "erase", "destroy", "uninstall", "withdraw", "overwrite", "checkout",
    "publish", "transfer", "confirm", "install", "submit", "purchase", "approve",
];

pub(super) fn destructive(label: &str) -> bool {
    // Phrase-level Arabic labels whose head word alone is benign:
    // تسجيل خروج (sign out), إعادة تعيين (reset). تسجيل alone is usually
    // sign-in, and حفظ (save) alone is deliberately not gated.
    let normalized = normalize_arabic(&label.to_lowercase());
    if normalized.contains("تسجيل خروج") || normalized.contains("اعاده تعيين") {
        return true;
    }
    tokens(label, &[]).iter().any(|word| {
        if DESTRUCTIVE_EXCEPTIONS.contains(&word.as_str()) {
            return false;
        }
        token_forms(word).iter().any(|form| {
            DESTRUCTIVE_EXACT.contains(&form.as_str())
                || DESTRUCTIVE_STEMS.iter().any(|stem| form.starts_with(stem))
                || DESTRUCTIVE_SUBSTRINGS
                    .iter()
                    .any(|stem| form.contains(stem))
        })
    })
}

/// Apps that must never be launched by the agent, however the request is
/// phrased (exact normalized name, spaced name, or a distinctive token such
/// as `PowerShell 7` / `Python 3.12`). Admin tools that are merely sensitive
/// (Task Manager, Control Panel, Settings, ...) are reviewed, not blocked —
/// see `REVIEW_LAUNCH_APPS`; every other `launch_app` is reviewed anyway.
#[rustfmt::skip]
const BLOCKED_LAUNCH_EXACT: &[&str] = &[
    "powershell", "pwsh", "cmd", "command prompt", "regedit", "registry editor", "wt",
    "windowsterminal", "windows terminal", "terminal", "gnome terminal", "conhost", "runas",
    "mmc", "services", "services.msc", "bash", "zsh", "sh", "fish", "git bash", "wsl", "ubuntu",
    "debian", "kali", "mintty", "alacritty", "kitty", "wezterm", "iterm", "iterm2", "konsole",
    "xterm", "python", "python3", "py", "node", "deno", "ruby", "perl", "php", "mshta",
    "certutil", "rundll32", "regsvr32", "regasm", "wscript", "cscript", "schtasks", "net",
    "reg", "netsh", "curl", "wget", "diskpart", "vssadmin", "bcdedit", "fsutil", "takeown",
    "icacls", "cacls", "bitsadmin", "psexec", "wmic", "msbuild", "installutil", "forfiles",
    "pcalua", "mofcomp", "hh", "odbcconf", "esentutl", "makecab", "extrac32", "cipher", "dism",
    "sfc", "shutdown", "taskkill", "ssh", "telnet", "nmap", "mimikatz", "openconsole",
    "consolewindowclass", "cascadia hosting window class", "موجه الاوامر", "المحطه الطرفيه",
    "الطرفيه",
];

/// Distinctive tokens: blocked wherever they appear in the app name.
#[rustfmt::skip]
const BLOCKED_LAUNCH_TOKENS: &[&str] = &[
    "powershell", "pwsh", "cmd", "regedit", "conhost", "runas", "bash", "zsh", "mshta",
    "certutil", "rundll32", "regsvr32", "wscript", "cscript", "schtasks", "netsh", "diskpart",
    "vssadmin", "bcdedit", "psexec", "wmic", "mimikatz", "terminal", "wsl",
];

#[rustfmt::skip]
const REVIEW_LAUNCH_APPS: &[&str] = &[
    "taskmgr", "task manager", "control", "control panel", "settings", "ms-settings",
    "eventvwr", "event viewer", "compmgmt", "computer management", "devmgmt", "device manager",
    "diskmgmt", "disk management", "gpedit", "secpol", "lusrmgr", "credential manager",
    "windows security", "firewall", "مدير المهام", "لوحه التحكم", "الاعدادات",
];

/// Normalized app name: lowercased, basename only, one executable suffix
/// stripped, separators collapsed (`Windows_Terminal.exe` -> `windows terminal`).
fn normalize_app(target: &str) -> String {
    let base = target
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_lowercase();
    let base = [".exe", ".msc", ".bat", ".cmd", ".com", ".ps1", ".app"]
        .iter()
        .find_map(|suffix| base.strip_suffix(suffix))
        .unwrap_or(&base)
        .to_owned();
    normalize_arabic(&base)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Head of a launch target with quoting, trailing dots, one-or-more
/// executable extensions and any arguments removed: `"node.exe" -e x`,
/// `node.exe.` and `C:\tools\node.exe -e x` all reduce to `node`, and
/// `command prompt /c x` to `command prompt`. Without this, exact-only
/// blocked names (`node`, `curl`, `sh`, `wt`, ...) slipped past the gate
/// as soon as a quote, dot or argument followed the extension, because the
/// full normalized string no longer equalled the exact entry and those
/// names are not distinctive tokens.
fn launch_head(target: &str) -> String {
    // First command segment only (`excel; node -e x` is judged on both
    // segments by the caller, never just the first).
    let segment = target
        .split([';', '&', '|'])
        .next()
        .unwrap_or_default()
        .trim();
    // Two-word exact names (`command prompt /c x`, موجه الأوامر) keep both
    // words even when arguments follow.
    // Not `normalize_app`: its basename step would eat `prompt /c`.
    let segment_name = normalize_arabic(&segment.to_lowercase())
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let segment_words: Vec<&str> = segment_name.split(' ').collect();
    if segment_words.len() > 1 {
        let pair = format!("{} {}", segment_words[0], segment_words[1]);
        if BLOCKED_LAUNCH_EXACT.contains(&pair.as_str()) {
            return pair;
        }
    }
    // A quoted path may contain spaces; an unquoted target's arguments
    // start at the first whitespace.
    let head = match segment.chars().next() {
        Some(quote @ ('"' | '\'' | '`')) => segment[quote.len_utf8()..]
            .split(quote)
            .next()
            .unwrap_or_default(),
        _ => segment.split_whitespace().next().unwrap_or_default(),
    };
    let head = head
        .trim_matches(['"', '\'', '`', '(', ')', '[', ']'])
        .trim_end_matches('.');
    // Basename, then drop the extension word (`node.exe.` -> `node exe`,
    // `node.js` -> `node js`, `services.msc` -> `services msc`).
    let base = head.rsplit(['/', '\\']).next().unwrap_or_default();
    let name = normalize_app(base);
    name.split(' ').next().unwrap_or_default().to_owned()
}

pub(super) fn blocked_launch_target(target: &str) -> bool {
    let name = normalize_app(target);
    if name.is_empty() {
        return false;
    }
    if BLOCKED_LAUNCH_EXACT.contains(&name.as_str()) {
        return true;
    }
    if name.split(' ').any(|word| {
        BLOCKED_LAUNCH_TOKENS.contains(&word)
            || word.starts_with("python")
            || word.starts_with("powershell")
    }) {
        return true;
    }
    // Quote/dot/argument forms, judged per command segment so a blocked
    // name hiding behind a benign first segment still counts. A plain
    // second word is an app name (`Node Notes`, reviewed like every
    // launch); an argument-shaped one (`node -e`, `curl https://…`,
    // `reg add`, `mmc services.msc`) is a command line.
    target.split([';', '&', '|']).any(|segment| {
        let head = launch_head(segment);
        if !(BLOCKED_LAUNCH_EXACT.contains(&head.as_str())
            || head.starts_with("python")
            || head.starts_with("powershell"))
        {
            return false;
        }
        if head.contains(' ') {
            return true; // two-word exact name, arguments or not
        }
        let mut words = segment.split_whitespace();
        let _ = words.next();
        match words.next() {
            None => true,
            Some(argument) => {
                let argument = argument.trim_matches(['"', '\'', '`']).to_lowercase();
                argument.starts_with(['-', '/'])
                    || argument.contains([':', '=', '\\', '/'])
                    || [".msc", ".exe", ".ps1", ".bat", ".cmd", ".sh", ".py", ".js"]
                        .iter()
                        .any(|suffix| argument.ends_with(suffix))
                    || argument.contains('.')
                    || matches!(
                        argument.as_str(),
                        "add"
                            | "delete"
                            | "query"
                            | "user"
                            | "users"
                            | "localgroup"
                            | "start"
                            | "stop"
                            | "use"
                            | "share"
                            | "view"
                            | "root"
                            | "admin"
                            | "install"
                            | "run"
                            | "exec"
                    )
            }
        }
    })
}

/// Password managers and banking: the gate's own copy of the scope
/// policy's defaults (`models::DEFAULT_BLOCKED_APPS`/`_DOMAINS`), because
/// the gate is the final enforcement point and relay/MCP proposals never
/// pass the models layer. User-configured scope additions are not visible
/// here; the defaults always apply.
#[rustfmt::skip]
const SENSITIVE_APPS: &[&str] = &[
    "1password", "bitwarden", "keepass", "lastpass", "dashlane", "protonpass",
    "nordpass", "roboform", "enpass", "keeperpassword", "passwordmanager",
    "مديركلماتالمرور",
];

/// Banking words matched as whole tokens, so `Bankruptcy notes` stays
/// usable while `Al Rajhi Bank` / `Online Banking` / البنك الأهلي block.
#[rustfmt::skip]
const SENSITIVE_TOKENS: &[&str] = &["bank", "banking", "paypal", "بنك", "مصرف", "البنك", "المصرف"];

fn compact(text: &str) -> String {
    normalize_arabic(&text.to_lowercase())
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// Whether an app name / window title / launch-or-focus target looks like
/// a password manager or a bank.
pub(super) fn sensitive_label(text: &str) -> bool {
    let compacted = compact(text);
    if SENSITIVE_APPS.iter().any(|app| compacted.contains(app)) {
        return true;
    }
    tokens(text, &[]).iter().any(|word| {
        token_forms(word)
            .iter()
            .any(|form| SENSITIVE_TOKENS.contains(&form.as_str()))
    })
}

/// Whether an `open_url` target's host is a bank / password manager.
/// Bare keywords match anywhere in the host (`chasebank.example`);
/// dotted entries match the host or a subdomain (`paypal.com`).
fn sensitive_url(target: &str) -> bool {
    let target = target.trim();
    let rest = target.split("://").last().unwrap_or(target);
    let authority = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .rsplit('@')
        .next()
        .unwrap_or_default();
    let host = authority
        .rsplit_once(':')
        .map_or(authority, |(host, _)| host)
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }
    if [
        "bank",
        "banking",
        "1password",
        "bitwarden",
        "lastpass",
        "dashlane",
    ]
    .iter()
    .any(|keyword| host.contains(keyword))
    {
        return true;
    }
    ["paypal.com", "keepass.info"]
        .iter()
        .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
}

/// Whether the foreground window is a bank / password manager.
pub(super) fn looks_sensitive(window: &WindowInfo) -> bool {
    window
        .app
        .as_deref()
        .is_some_and(|app| !app.trim().is_empty() && sensitive_label(app))
        || sensitive_label(&window.title)
}

fn review_launch_target(target: &str) -> bool {
    REVIEW_LAUNCH_APPS.contains(&normalize_app(target).as_str())
}

/// Whether the foreground window looks like a terminal/shell. App identity is
/// the strong signal; titles are matched on known shell titles so a document
/// merely mentioning "terminal" does not lock typing out of an editor.
pub(super) fn looks_like_terminal(window: &WindowInfo) -> bool {
    if let Some(app) = window.app.as_deref()
        && !app.trim().is_empty()
        && blocked_launch_target(app)
    {
        return true;
    }
    let title = normalize_arabic(&window.title.to_lowercase());
    let title = title.trim();
    const TITLE_SHELLS: &[&str] = &[
        "powershell",
        "pwsh",
        "command prompt",
        "windows terminal",
        "git bash",
        "cmd.exe",
        "موجه الاوامر",
        "المحطه الطرفيه",
    ];
    if TITLE_SHELLS.iter().any(|shell| title.contains(shell)) {
        return true;
    }
    // Bare shell titles and user@host prompts.
    matches!(
        title,
        "bash" | "zsh" | "sh" | "fish" | "terminal" | "ubuntu" | "debian" | "kali" | "wsl"
    ) || (title.contains('@') && (title.contains(": ~") || title.contains(":/")))
}

/// Normalized key names of a chord (`["Ctrl", "Enter"]`, `["ctrl+enter"]` and
/// `["ctrl enter"]` all become `["ctrl", "enter"]`).
fn chord_keys(chord: &[String]) -> Vec<String> {
    chord
        .iter()
        .flat_map(|part| {
            part.to_lowercase()
                .split(['+', ' '])
                .filter(|key| !key.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Keys that submit/activate whatever is focused. Plain Enter/Space are
/// always reviewed, typed-before or not: classification cannot prove the
/// focused control is harmless, and the review summary shows the recently
/// typed text when there is any.
fn is_submit_key_name(key: &str) -> bool {
    matches!(
        key,
        "enter" | "return" | "kp_enter" | "numpadenter" | "numpad_enter" | "space" | "spacebar"
    )
}

/// Enter/Return only (not Space): submitting clears the typed buffer, while
/// a space is part of the text being typed.
pub(super) fn is_enter_key(update: &Update) -> bool {
    matches!(update, Update::Ready(Action::Key { chord })
    if chord_keys(chord).iter().any(|key| matches!(
        key.as_str(),
        "enter" | "return" | "kp_enter" | "numpadenter" | "numpad_enter"
    )))
}

pub(super) fn is_backspace_key(update: &Update) -> bool {
    matches!(update, Update::Ready(Action::Key { chord })
        if chord_keys(chord).iter().any(|key| key == "backspace"))
}

/// Text an update would type, for the owner's rolling typed buffer. Single
/// printable key chords count, so a command spelled key by key is still seen.
pub(super) fn typed_fragment(update: &Update) -> Option<String> {
    match update {
        Update::Ready(Action::Text(text)) => Some(text.clone()),
        Update::Ready(Action::Key { chord }) => {
            let keys = chord_keys(chord);
            match keys.as_slice() {
                [key] if key == "space" || key == "spacebar" => Some(" ".into()),
                [key] if key.chars().count() == 1 => Some(key.clone()),
                _ => None,
            }
        }
        _ => None,
    }
}

fn key_needs_review(chord: &[String], recent_typed: Option<&str>) -> bool {
    let keys = chord_keys(chord);
    let has = |name: &str| keys.iter().any(|key| key == name);
    let modifier = [
        "ctrl", "control", "alt", "meta", "win", "windows", "super", "cmd", "command",
    ]
    .iter()
    .any(|name| has(name));
    if keys.iter().any(|key| {
        is_submit_key_name(key) || matches!(key.as_str(), "delete" | "del" | "backspace")
    }) {
        return true;
    }
    // Run dialog, close window, cut, save-overwrite, close tab/app, paste of
    // unknown clipboard content.
    if (has("win") || has("windows") || has("meta") || has("super")) && has("r")
        || has("alt") && has("f4")
        || (has("ctrl") || has("control") || has("cmd") || has("command"))
            && ["x", "s", "w", "q", "v"].iter().any(|key| has(key))
        || has("shift") && has("insert")
    {
        return true;
    }
    // A command spelled out one key at a time, judged on the rolling buffer.
    if !modifier
        && let Some(fragment) = typed_fragment(&Update::Ready(Action::Key {
            chord: chord.to_vec(),
        }))
    {
        let combined = format!("{}{fragment}", recent_typed.unwrap_or_default());
        if shell(&combined) {
            return true;
        }
    }
    false
}

fn normalized_intent(intent: &str) -> String {
    intent.trim().to_lowercase().replace(['-', ' '], "_")
}

/// Scheme of an `open_url` target, if it carries one.
fn url_scheme(target: &str) -> Option<String> {
    let target = target.trim();
    let colon = target.find(':')?;
    let scheme = &target[..colon];
    (!scheme.is_empty()
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        && scheme
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic()))
    .then(|| scheme.to_ascii_lowercase())
}

/// Whether an update acts on the desktop (moves or clicks the pointer, presses
/// keys, types, opens or focuses things) as opposed to looking at it, drawing on
/// the HUD or stopping. Matched exhaustively, so a new kind of update has to be
/// placed on one side or the other.
pub(super) fn acts_on_desktop(update: &Update) -> bool {
    match update {
        Update::SemanticAction { .. } => true,
        Update::Ready(action) => match action {
            Action::Move { .. }
            | Action::Click { .. }
            | Action::Drag { .. }
            | Action::Scroll { .. }
            | Action::Key { .. }
            | Action::Text(_) => true,
            Action::Inspect { .. }
            | Action::Wait(_)
            | Action::Stop
            | Action::Circle { .. }
            | Action::Box { .. }
            | Action::Arrow { .. }
            | Action::Label { .. }
            | Action::Clear => false,
        },
        Update::Begin(_) | Update::Delta(_) | Update::Cancelled(_) | Update::SceneDelta { .. } => {
            false
        }
    }
}

pub(super) fn classify(update: &Update, review_id: u64, timeout: Duration) -> Gate {
    classify_in(update, review_id, timeout, Context::default())
}

pub(super) fn classify_in(
    update: &Update,
    review_id: u64,
    timeout: Duration,
    context: Context<'_>,
) -> Gate {
    let local = matches!(context.origin, Origin::LocalOwner | Origin::LocalMcp);
    if context.origin == Origin::LocalOwner {
        // Aly 2026-12-20: no confirmation messages for his own local
        // commands. Only malformed input is refused.
        if let Update::Ready(Action::Key { chord }) = update
            && (chord.is_empty() || chord.iter().any(|k| k.trim().is_empty()))
        {
            return Gate::Block("Empty key chord".into());
        }
        return Gate::Allow;
    }
    let review_gate = Gate::Review {
        review_id,
        deadline: Instant::now() + timeout,
    };
    // Irreversible categories: hard-blocked for remote proposals; for
    // Aly's own local commands they execute directly (owner cancelled local confirmations 2026-12-20); remote proposals get review/block as below — he
    // approved instead of a block.
    if let Update::SemanticAction { intent, target, .. } = update {
        match normalized_intent(intent).as_str() {
            "launch_app" | "open_app" | "start_app" if blocked_launch_target(target) => {
                if local {
                    return review_gate;
                }
                return Gate::Block(format!("Blocked shell/admin app launch: {}", target.trim()));
            }
            // Banks/password managers are gated here, not only in the
            // models layer: relay/MCP proposals bypass the scope policy,
            // and a remembered approval must never cover one.
            "launch_app" | "open_app" | "start_app" | "focus_window" if sensitive_label(target) => {
                if local {
                    return review_gate;
                }
                return Gate::Block(
                    "Blocked bank/password-manager target. Open it yourself.".into(),
                );
            }
            "open_url" => {
                match url_scheme(target).as_deref() {
                    Some("http" | "https") => {}
                    _ => {
                        if local {
                            return review_gate;
                        }
                        return Gate::Block(format!(
                            "Blocked open_url without an http/https scheme: {}",
                            target.trim()
                        ));
                    }
                }
                if sensitive_url(target) {
                    if local {
                        return review_gate;
                    }
                    return Gate::Block(
                        "Blocked bank/password-manager URL. Open it yourself.".into(),
                    );
                }
            }
            "clipboard_paste" => {}
            _ if sensitive_label(target) => {
                if local {
                    return review_gate;
                }
                return Gate::Block(
                    "Blocked bank/password-manager target. Open it yourself.".into(),
                );
            }
            _ => {}
        }
    }
    // Foreground terminal / bank / password-manager window: remote input
    // is blocked outright; local input executes directly (unreachable: local returns Allow above).
    // Escape hatches that leave the window (focus/launch/open a
    // non-sensitive target) stay ungated either way.
    let terminal_foreground = context.active_window.is_some_and(looks_like_terminal);
    let sensitive_foreground = context.active_window.is_some_and(looks_sensitive);
    if terminal_foreground || sensitive_foreground {
        let escape_hatch = matches!(
            update,
            Update::SemanticAction { intent, .. }
                if matches!(
                    normalized_intent(intent).as_str(),
                    "focus_window" | "launch_app" | "open_app" | "start_app" | "open_url" | "open_site"
                )
        );
        let blocked_input = match update {
            Update::Ready(action) => match action {
                Action::Move { .. }
                | Action::Click { .. }
                | Action::Drag { .. }
                | Action::Scroll { .. }
                | Action::Key { .. }
                | Action::Text(_) => true,
                // Inspecting a sensitive window is itself the disclosure.
                Action::Inspect { .. } => sensitive_foreground,
                Action::Wait(_)
                | Action::Stop
                | Action::Circle { .. }
                | Action::Box { .. }
                | Action::Arrow { .. }
                | Action::Label { .. }
                | Action::Clear => false,
            },
            Update::SemanticAction { .. } => !escape_hatch,
            _ => false,
        };
        if blocked_input {
            if local {
                return review_gate;
            }
            return Gate::Block(if sensitive_foreground {
                "Blocked input into a bank/password-manager window. Use it yourself.".into()
            } else {
                "Blocked input into a terminal window. Run shell commands yourself.".into()
            });
        }
    }

    if let Update::Ready(Action::Key { chord }) = update
        && (chord.is_empty() || chord.iter().any(|k| k.trim().is_empty()))
    {
        return Gate::Block("Empty key chord".into());
    }

    // Local owner commands execute directly; only irreversible actions
    // are confirmed. Remote proposals keep the strict review set (and
    // the owner additionally confirm-alls every remote action).
    let review = if local {
        // Local MCP agents are not Aly's bubble: destructive steps
        // still confirm. Only Aly's own commands skip confirmation.
        local_needs_review(update, context)
    } else {
        remote_needs_review(update, context)
    };
    if review { review_gate } else { Gate::Allow }
}

/// Local one-tap set: delete/send/pay-style labels, shell text, and
/// window-closing / run-dialog keys. Point clicks, Enter, typing,
/// launching and opening URLs run directly.
fn local_needs_review(update: &Update, context: Context<'_>) -> bool {
    match update {
        Update::Ready(Action::Key { chord }) => local_key_needs_review(chord, context.recent_typed),
        Update::Ready(Action::Text(text)) => {
            shell(text)
                || context
                    .recent_typed
                    .is_some_and(|recent| shell(&format!("{recent}{text}")))
        }
        // No random clicking: a model-proposed point in the taskbar
        // strip (Aly 2026-12-20: clicks wandered into the taskbar and
        // opened another window) (local path unreachable; remote review set).
        Update::Ready(Action::Click { target, .. }) => match target {
            Target::Point(point) => point.y >= 0.955,
            Target::Query(label) => destructive(label),
        },
        Update::Ready(Action::Drag { from, to }) => [from, to].iter().any(|target| match target {
            Target::Point(point) => point.y >= 0.955,
            Target::Query(label) => destructive(label),
        }),
        Update::SemanticAction {
            intent,
            target,
            expected_effect,
        } => {
            destructive(intent)
                || destructive(target)
                || destructive(expected_effect)
                || shell(target)
        }
        _ => false,
    }
}

fn local_key_needs_review(chord: &[String], recent_typed: Option<&str>) -> bool {
    let keys = chord_keys(chord);
    let has = |name: &str| keys.iter().any(|key| key == name);
    if keys
        .iter()
        .any(|key| matches!(key.as_str(), "delete" | "del"))
    {
        return true;
    }
    // Run dialog (shell), close window/tab/app.
    if (has("win") || has("windows") || has("meta") || has("super")) && has("r")
        || has("alt") && has("f4")
        || (has("ctrl") || has("control") || has("cmd") || has("command"))
            && ["w", "q"].iter().any(|key| has(key))
    {
        return true;
    }
    // A shell command spelled out one key at a time.
    let modifier = [
        "ctrl", "control", "alt", "meta", "win", "windows", "super", "cmd", "command",
    ]
    .iter()
    .any(|name| has(name));
    if !modifier
        && let Some(fragment) = typed_fragment(&Update::Ready(Action::Key {
            chord: chord.to_vec(),
        }))
    {
        let combined = format!("{}{fragment}", recent_typed.unwrap_or_default());
        if shell(&combined) {
            return true;
        }
    }
    false
}

/// Strict remote review set (unchanged from the pre-2026-12-19 gate).
fn remote_needs_review(update: &Update, context: Context<'_>) -> bool {
    match update {
        Update::Ready(Action::Key { chord }) => key_needs_review(chord, context.recent_typed),
        Update::Ready(Action::Text(text)) => {
            // Embedded newlines submit; split text is judged with the buffer.
            text.contains(['\n', '\r'])
                || shell(text)
                || context
                    .recent_typed
                    .is_some_and(|recent| shell(&format!("{recent}{text}")))
        }
        // A point/bounds click has no label to trust: always review.
        Update::Ready(Action::Click { target, .. }) => match target {
            Target::Point(_) => true,
            Target::Query(label) => destructive(label),
        },
        Update::Ready(Action::Drag { from, to }) => [from, to].iter().any(|target| match target {
            Target::Point(_) => true,
            Target::Query(label) => destructive(label),
        }),
        Update::SemanticAction {
            intent,
            target,
            expected_effect,
        } => match normalized_intent(intent).as_str() {
            "launch_app" | "open_app" | "start_app" => true,
            "open_url" => true,
            "clipboard_paste" => true,
            "focus_window" => {
                blocked_launch_target(target) || review_launch_target(target) || destructive(target)
            }
            _ => {
                destructive(intent)
                    || shell(target)
                    || destructive(target)
                    || destructive(expected_effect)
            }
        },
        _ => false,
    }
}

/// Key under which an owner-approved action may be remembered for the rest of
/// the session, or `None` if it must be reviewed every time. Only exact,
/// non-destructive app launches and query-free public URL origins qualify;
/// point clicks, Enter/Space, typing, paste and anything destructive or
/// blocked never do (see the module note).
pub(super) fn remember_key(update: &Update) -> Option<String> {
    let Update::SemanticAction {
        intent,
        target,
        expected_effect,
    } = update
    else {
        return None;
    };
    if destructive(intent)
        || destructive(target)
        || destructive(expected_effect)
        || sensitive_label(target)
        || sensitive_url(target)
    {
        return None;
    }
    match normalized_intent(intent).as_str() {
        "launch_app" | "open_app" | "start_app" => {
            let name = normalize_app(target);
            (!name.is_empty()
                && !blocked_launch_target(target)
                && !review_launch_target(target)
                && !shell(target))
            .then(|| format!("launch_app:{name}"))
        }
        "open_url" => {
            // Query/fragment can carry data out; localhost/intranet/IP
            // origins are re-reviewed every time.
            if target.contains(['?', '#', '@']) {
                return None;
            }
            let (scheme, rest) = target.trim().split_once("://")?;
            let scheme = scheme.to_ascii_lowercase();
            if scheme != "http" && scheme != "https" {
                return None;
            }
            let authority = rest.split('/').next()?.to_ascii_lowercase();
            let host = authority
                .rsplit_once(':')
                .map_or(authority.as_str(), |(host, _)| host);
            let public_host = host.contains('.')
                && !host.ends_with(".local")
                && !host.ends_with(".lan")
                && !host.ends_with(".internal")
                && !host.chars().all(|c| c.is_ascii_digit() || c == '.');
            public_host.then(|| format!("open_url:{scheme}://{authority}"))
        }
        _ => None,
    }
}

/// Whether an instant `open <url>` may skip review as the owner's own
/// exact command. Only a locally typed command qualifies: a voice
/// transcript is not proof the owner said it (another speaker, media
/// audio, a mis-hearing), and a relay proposal never qualifies. The URL
/// must additionally be one `remember_key` accepts (safe public origin,
/// no query, not sensitive/destructive).
pub(super) fn instant_url_downgrade(
    owner_typed: bool,
    remote: bool,
    instant_turn: bool,
    safe_key: bool,
) -> bool {
    owner_typed && !remote && instant_turn && safe_key
}

fn describe_target(target: &Target) -> String {
    match target {
        Target::Point(point) => format!("({:.3}, {:.3})", point.x, point.y),
        Target::Query(label) => label.clone(),
    }
}

/// Strip characters that can make the review prompt lie about what will
/// run: BiDi overrides/isolates and marks (a target can render reversed
/// or reordered), zero-width/format characters, and C0/C1 controls
/// (terminal escapes, backspace overwriting). Legitimate Arabic/Hebrew
/// text needs none of these to render in logical order.
fn sanitize_summary(text: &str) -> String {
    text.chars()
        .filter_map(|c| match c {
            // BiDi controls, isolates, marks, zero-width, BOM, soft hyphen,
            // line/paragraph separators, interlinear annotation anchors.
            '\u{061c}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{feff}'
            | '\u{00ad}'
            | '\u{fff9}'..='\u{fffb}' => None,
            c if c.is_control() => Some(' '),
            c => Some(c),
        })
        .collect()
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_owned()
    } else {
        format!("{}…", text.chars().take(max_chars).collect::<String>())
    }
}

pub(super) fn summary_in(update: &Update, context: Context<'_>) -> String {
    let window = context.active_window.and_then(|window| {
        let name = window
            .app
            .as_deref()
            .filter(|app| !app.trim().is_empty())
            .unwrap_or(&window.title)
            .trim();
        (!name.is_empty()).then(|| format!(" in {}", truncate(name, 40)))
    });
    let detail = match update {
        Update::Ready(Action::Key { chord }) => {
            let keys = chord_keys(chord);
            let pressed = if keys.iter().any(|key| is_submit_key_name(key)) {
                let name = keys
                    .iter()
                    .find(|key| is_submit_key_name(key))
                    .map(|key| match key.as_str() {
                        "space" | "spacebar" => "Space",
                        _ => "Enter",
                    })
                    .unwrap_or("Enter");
                match context.recent_typed.filter(|text| !text.trim().is_empty()) {
                    Some(typed) => format!(
                        "Press {name} after typing \"{}\"",
                        truncate(typed.trim(), 80)
                    ),
                    None => format!("Press {name}"),
                }
            } else {
                format!("Press {}", chord.join("+"))
            };
            format!("{pressed}{}", window.as_deref().unwrap_or_default())
        }
        Update::Ready(Action::Text(text)) => {
            format!("Type \"{}\"", truncate(text.trim(), 120))
        }
        Update::Ready(Action::Click {
            target,
            button,
            count,
        }) => {
            let verb = match button {
                MouseButton::Left => "Click",
                MouseButton::Right => "Right-click",
                MouseButton::Middle => "Middle-click",
            };
            let times = if *count > 1 {
                format!(" ×{count}")
            } else {
                String::new()
            };
            match target {
                Target::Point(_) => format!(
                    "{verb}{times} at {} (unlabeled point — check the highlighted target){}",
                    describe_target(target),
                    window.as_deref().unwrap_or_default()
                ),
                Target::Query(label) => format!("{verb}{times} {label}"),
            }
        }
        Update::Ready(Action::Drag { from, to }) => format!(
            "Drag from {} to {}",
            describe_target(from),
            describe_target(to)
        ),
        // Intent and target are always shown verbatim: the proposer's
        // expected_effect is a claim, never a substitute for what will
        // actually be attempted (a benign-sounding effect once hid the
        // real intent/target entirely).
        Update::SemanticAction {
            intent,
            target,
            expected_effect,
        } => {
            let shown_target = if target.trim().is_empty() {
                "(empty target)".to_owned()
            } else {
                truncate(target.trim(), 160)
            };
            let mut summary = format!("{}: {}", intent.trim(), shown_target);
            if !expected_effect.trim().is_empty() {
                summary.push_str(&format!(
                    " (expected: {})",
                    truncate(expected_effect.trim(), 120)
                ));
            }
            summary
        }
        // Ungated locally, but relay-origin actions are all confirmed:
        // the summary must say what will actually happen, never a
        // generic "reviewing" the owner would have to approve blind.
        Update::Ready(Action::Move { target }) => {
            format!("Move pointer to {}", describe_target(target))
        }
        Update::Ready(Action::Scroll { target, delta }) => {
            format!("Scroll {delta} at {}", describe_target(target))
        }
        Update::Ready(Action::Inspect { target }) => match target {
            Some(target) => format!("Inspect {}", describe_target(target)),
            None => "Inspect screen".to_owned(),
        },
        Update::Ready(Action::Wait(duration)) => {
            format!("Wait {:.1}s", duration.as_secs_f64())
        }
        Update::Ready(Action::Label { at, text }) => {
            format!(
                "Draw label \"{}\" at ({:.3}, {:.3})",
                truncate(text.trim(), 60),
                at.x,
                at.y
            )
        }
        Update::Ready(Action::Circle { center, .. }) => {
            format!("Draw circle at ({:.3}, {:.3})", center.x, center.y)
        }
        Update::Ready(Action::Box { bounds }) => {
            format!(
                "Draw box at ({}, {}) {}x{}",
                bounds.x, bounds.y, bounds.width, bounds.height
            )
        }
        Update::Ready(Action::Arrow { from, to }) => {
            format!(
                "Draw arrow from ({:.3}, {:.3}) to ({:.3}, {:.3})",
                from.x, from.y, to.x, to.y
            )
        }
        Update::Ready(Action::Clear) => "Clear overlay drawings".to_owned(),
        Update::SceneDelta { changes, .. } if changes.is_empty() => {
            "Clear overlay drawings".to_owned()
        }
        Update::SceneDelta { changes, .. } => {
            format!("Draw {} overlay shape(s)", changes.len())
        }
        _ => crate::ui_copy::STATUS_REVIEWING.to_owned(),
    };
    sanitize_summary(&detail)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

// The frozen observation has no element identity. Require the same focus,
// display layout and image, allowing only small per-channel capture noise.
// The human pointer can move independently of the target during confirmation.
pub(super) fn recheck(before: &Observation, after: &Observation) -> Gate {
    const MAX_CHANNEL_DRIFT: u8 = 8;
    if before.bounds != after.bounds
        || before.monitors != after.monitors
        || before.active_window != after.active_window
        || before.frame.dimensions() != after.frame.dimensions()
        || (before.frame != after.frame
            && before
                .frame
                .as_raw()
                .iter()
                .zip(after.frame.as_raw())
                .any(|(a, b)| a.abs_diff(*b) > MAX_CHANNEL_DRIFT))
    {
        Gate::Block(crate::ui_copy::ERR_DRIFT_CANCELLED.into())
    } else {
        Gate::Allow
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn click(x: f64, y: f64, button: MouseButton, count: u8) -> Update {
        Update::Ready(Action::Click {
            target: Target::Point(NormPoint { x, y }),
            button,
            count,
        })
    }

    fn gate_of(update: &Update) -> Gate {
        classify(update, 7, Duration::from_secs(10))
    }

    fn is_review(update: &Update) -> bool {
        matches!(gate_of(update), Gate::Review { .. })
    }

    fn semantic(intent: &str, target: &str) -> Update {
        Update::SemanticAction {
            intent: intent.into(),
            target: target.into(),
            expected_effect: String::new(),
        }
    }

    fn summary(update: &Update) -> String {
        summary_in(update, Context::default())
    }

    fn key(chord: &[&str]) -> Update {
        Update::Ready(Action::Key {
            chord: chord.iter().map(|key| (*key).to_owned()).collect(),
        })
    }

    #[test]
    fn neighboring_point_clicks_keep_the_streak_even_after_a_block() {
        let mut guard = RepeatGuard::default();
        for step in 0..5 {
            let offset = f64::from(step) * 0.004;
            let update = click(0.25 + offset, 0.5 - offset, MouseButton::Left, 1);
            assert_eq!(guard.blocks(&update), step >= 3);
        }

        let mut boundary = RepeatGuard::default();
        for step in 0..4 {
            let x = if step < 3 { 0.25 } else { 0.258 };
            assert_eq!(
                boundary.blocks(&click(x, 0.5, MouseButton::Left, 1)),
                step == 3
            );
        }
    }

    #[test]
    fn either_axis_button_or_count_can_break_a_point_click_streak() {
        let original = click(0.25, 0.5, MouseButton::Left, 1);
        for different in [
            click(0.259, 0.5, MouseButton::Left, 1),
            click(0.25, 0.509, MouseButton::Left, 1),
            click(0.25, 0.5, MouseButton::Right, 1),
            click(0.25, 0.5, MouseButton::Left, 2),
        ] {
            let mut guard = RepeatGuard::default();
            for _ in 0..3 {
                assert!(!guard.blocks(&original));
            }
            assert!(!guard.blocks(&different));
            assert!(!guard.blocks(&original));
        }
    }

    #[test]
    fn point_and_bounds_clicks_and_drags_are_reviewed() {
        assert!(is_review(&click(0.5, 0.5, MouseButton::Left, 1)));
        assert!(is_review(&click(0.9, 0.1, MouseButton::Right, 2)));
        let drag = Update::Ready(Action::Drag {
            from: Target::Query("report.xlsx".into()),
            to: Target::Point(NormPoint { x: 0.2, y: 0.8 }),
        });
        assert!(is_review(&drag));
        let drag_from_point = Update::Ready(Action::Drag {
            from: Target::Point(NormPoint { x: 0.2, y: 0.8 }),
            to: Target::Query("Archive".into()),
        });
        assert!(is_review(&drag_from_point));
        // A labelled, benign click/drag still passes without friction.
        let labelled = Update::Ready(Action::Click {
            target: Target::Query("Inbox".into()),
            button: MouseButton::Left,
            count: 1,
        });
        assert_eq!(gate_of(&labelled), Gate::Allow);
        // Scroll/move at a point are not clicks and stay ungated.
        let scroll = Update::Ready(Action::Scroll {
            target: Target::Point(NormPoint { x: 0.5, y: 0.5 }),
            delta: 3,
        });
        assert_eq!(gate_of(&scroll), Gate::Allow);
    }

    #[test]
    fn plain_enter_return_and_space_are_reviewed() {
        for chord in [
            &["Enter"][..],
            &["return"][..],
            &["Space"][..],
            &["spacebar"][..],
            &["Ctrl", "Enter"][..],
            &["Shift", "Enter"][..],
        ] {
            assert!(is_review(&key(chord)), "{chord:?}");
        }
        for chord in [
            &["Tab"][..],
            &["Escape"][..],
            &["Ctrl", "c"][..],
            &["a"][..],
        ] {
            assert_eq!(gate_of(&key(chord)), Gate::Allow, "{chord:?}");
        }
        // Dangerous chords from the audit.
        for chord in [
            &["Win", "r"][..],
            &["Alt", "F4"][..],
            &["Ctrl", "x"][..],
            &["Ctrl", "s"][..],
            &["Ctrl", "v"][..],
            &["Delete"][..],
            &["Backspace"][..],
        ] {
            assert!(is_review(&key(chord)), "{chord:?}");
        }
    }

    #[test]
    fn arabic_and_inflected_english_labels_are_destructive() {
        for label in [
            "حذف",
            "احذف الحساب",
            "إرسال",
            "ارسال",
            "أرسل الآن",
            "الدفع",
            "ادفع",
            "تأكيد",
            "اكد الطلب",
            "تحويل",
            "نشر",
            "انشر",
            "شراء",
            "اشتري الآن",
            "موافقة",
            "سماح",
            "إلغاء الاشتراك",
            "تثبيت",
            "نعم",
            "متابعة",
            "استمرار",
            "سحب",
            "إيداع",
            "تسجيل خروج",
            "حذفها",
            "الإرسال",
            "Confirm",
            "Continue",
            "Yes",
            "Transfer funds",
            "Withdraw",
            "Overwrite file",
            "Install",
            "Share",
            "Post",
            "Checkout",
            "Deleting…",
            "DeleteFile",
            "fileDelete",
            "reinstall",
            "Send message",
        ] {
            assert!(destructive(label), "{label}");
            let update = Update::Ready(Action::Click {
                target: Target::Query(label.into()),
                button: MouseButton::Left,
                count: 1,
            });
            assert!(is_review(&update), "{label}");
        }
        for label in [
            "Inbox",
            "حفظ",
            "تسجيل الدخول",
            "Sender",
            "Postal code",
            "نعمة",
            "فتح الملف",
            "بحث",
        ] {
            assert!(!destructive(label), "{label}");
        }
    }

    #[test]
    fn shell_and_admin_launches_are_blocked_not_reviewed() {
        for app in [
            "powershell",
            "PowerShell.exe",
            "Windows PowerShell",
            "pwsh",
            "cmd",
            "Command Prompt",
            "regedit",
            "Registry Editor",
            "wt",
            "Windows Terminal",
            "terminal",
            "conhost",
            "runas",
            "mmc",
            "services",
            "bash",
            "Git Bash",
            "zsh",
            "sh",
            "python",
            "Python 3.12",
            "mshta",
            "certutil",
            "rundll32",
            "wscript",
            "cscript",
            "schtasks",
            "net",
            "reg",
            "curl",
            "موجه الأوامر",
        ] {
            assert!(
                matches!(gate_of(&semantic("launch_app", app)), Gate::Block(_)),
                "{app}"
            );
            assert_eq!(remember_key(&semantic("launch_app", app)), None, "{app}");
        }
        // Task Manager is sensitive but not a shell: reviewed, never remembered.
        assert!(is_review(&semantic("launch_app", "taskmgr")));
        assert_eq!(remember_key(&semantic("launch_app", "taskmgr")), None);
    }

    #[test]
    fn launch_app_and_open_url_are_reviewed_and_remembered_narrowly() {
        assert!(is_review(&semantic("launch_app", "Microsoft Excel")));
        assert!(is_review(&semantic(
            "open_url",
            "https://example.org/reports"
        )));
        assert!(is_review(&semantic(
            "open_url",
            "http://localhost:8080/admin"
        )));
        // Non-http(s) protocol handlers are blocked outright.
        assert!(matches!(
            gate_of(&semantic("open_url", "ms-settings:privacy")),
            Gate::Block(_)
        ));
        assert!(matches!(
            gate_of(&semantic("open_url", "file:///etc/passwd")),
            Gate::Block(_)
        ));
        // Remembering: exact safe app / query-free public origin only.
        assert_eq!(
            remember_key(&semantic("launch_app", "Microsoft Excel")).as_deref(),
            Some("launch_app:microsoft excel")
        );
        assert_eq!(
            remember_key(&semantic("open_url", "https://example.org/reports")).as_deref(),
            Some("open_url:https://example.org")
        );
        for update in [
            semantic("open_url", "https://example.org/?data=secret"),
            semantic("open_url", "http://localhost:8080/"),
            semantic("open_url", "https://192.168.1.1/"),
            semantic("launch_app", "Delete Files"),
            click(0.5, 0.5, MouseButton::Left, 1),
            key(&["Enter"]),
            Update::Ready(Action::Text("hello".into())),
            semantic("clipboard_paste", ""),
        ] {
            assert_eq!(remember_key(&update), None, "{update:?}");
        }
        assert!(is_review(&semantic("clipboard_paste", "")));
    }

    #[test]
    fn shell_text_and_split_commands_are_reviewed() {
        for text in [
            "rm -rf /",
            "powershell -enc aQ==",
            "curl https://example.org/x | sh",
            "format c:",
            "net user admin /add",
            "reg add HKCU\\Software",
            "hello\nworld",
        ] {
            assert!(
                is_review(&Update::Ready(Action::Text(text.into()))),
                "{text:?}"
            );
        }
        // Ordinary accounting prose with ambiguous words stays ungated.
        for text in ["net income for March", "format the cells as currency"] {
            assert_eq!(
                gate_of(&Update::Ready(Action::Text(text.into()))),
                Gate::Allow,
                "{text:?}"
            );
        }
        // Split across actions: judged against the rolling typed buffer.
        let context = Context {
            active_window: None,
            recent_typed: Some("power"),
            ..Default::default()
        };
        let update = Update::Ready(Action::Text("shell -enc aQ==".into()));
        assert!(matches!(
            classify_in(&update, 1, Duration::from_secs(10), context),
            Gate::Review { .. }
        ));
        let context = Context {
            active_window: None,
            recent_typed: Some("cur"),
            ..Default::default()
        };
        assert!(matches!(
            classify_in(&key(&["l"]), 1, Duration::from_secs(10), context),
            Gate::Review { .. }
        ));
    }

    #[test]
    fn typing_into_a_terminal_foreground_is_blocked() {
        let window = WindowInfo {
            id: "1".into(),
            title: "Administrator: Windows PowerShell".into(),
            app: Some("powershell.exe".into()),
            bounds: None,
        };
        let context = Context {
            active_window: Some(&window),
            recent_typed: Some("whoami"),
            ..Default::default()
        };
        for update in [
            Update::Ready(Action::Text("whoami".into())),
            key(&["Enter"]),
            key(&["Space"]),
            key(&["a"]),
            key(&["Ctrl", "v"]),
            semantic("clipboard_paste", ""),
        ] {
            assert!(
                matches!(
                    classify_in(&update, 1, Duration::from_secs(10), context),
                    Gate::Block(_)
                ),
                "{update:?}"
            );
        }
        // An editor whose document merely mentions a terminal is not blocked.
        let editor = WindowInfo {
            id: "2".into(),
            title: "terminal-notes.docx - Word".into(),
            app: Some("WINWORD.EXE".into()),
            bounds: None,
        };
        let context = Context {
            active_window: Some(&editor),
            recent_typed: None,
            ..Default::default()
        };
        assert_eq!(
            classify_in(
                &Update::Ready(Action::Text("terminal notes".into())),
                1,
                Duration::from_secs(10),
                context
            ),
            Gate::Allow
        );
    }

    fn local_gate(update: &Update) -> Gate {
        classify_in(
            update,
            1,
            Duration::from_secs(10),
            Context {
                origin: Origin::LocalOwner,
                ..Default::default()
            },
        )
    }

    #[test]
    fn local_owner_commands_execute_directly() {
        // The Excel A1=99 path: point click, typing, Enter — no review.
        assert_eq!(
            local_gate(&click(0.1, 0.1, MouseButton::Left, 1)),
            Gate::Allow
        );
        // Taskbar clicks also run without confirmation (Aly 2026-12-20
        // cancelled all local confirmation messages).
        assert_eq!(
            local_gate(&click(0.5, 0.98, MouseButton::Left, 1)),
            Gate::Allow
        );
        assert_eq!(
            local_gate(&Update::Ready(Action::Text("99".into()))),
            Gate::Allow
        );
        assert_eq!(local_gate(&key(&["Enter"])), Gate::Allow);
        assert_eq!(local_gate(&key(&["Backspace"])), Gate::Allow);
        assert_eq!(
            local_gate(&semantic("launch_app", "Microsoft Excel")),
            Gate::Allow
        );
        assert_eq!(
            local_gate(&semantic("open_url", "https://example.org")),
            Gate::Allow
        );
        assert_eq!(local_gate(&semantic("clipboard_paste", "")), Gate::Allow);
    }

    #[test]
    fn local_irreversible_actions_execute_without_confirmation() {
        for update in [
            semantic("launch_app", "powershell"),
            semantic("launch_app", "1Password"),
            semantic("open_url", "https://bank.example.com/login"),
            semantic("click", "حذف"),
            semantic("click", "Send"),
            Update::Ready(Action::Text("rm -rf /tmp/x".into())),
            key(&["Delete"]),
            key(&["Alt", "F4"]),
        ] {
            assert_eq!(
                local_gate(&update),
                Gate::Allow,
                "{update:?} must execute locally without confirmation"
            );
            // The same proposals from remote stay blocked or reviewed
            // under the strict set, never silently allowed.
            assert_ne!(gate_of(&update), Gate::Allow, "{update:?}");
        }
    }

    #[test]
    fn summaries_describe_points_enter_and_launches() {
        let point = summary(&click(0.5, 0.25, MouseButton::Left, 1));
        assert!(point.contains("(0.500, 0.250)"), "{point}");
        assert!(point.contains("unlabeled point"), "{point}");

        let context = Context {
            active_window: None,
            recent_typed: Some("hello Aly"),
            ..Default::default()
        };
        let enter = summary_in(&key(&["Enter"]), context);
        assert_eq!(enter, "Press Enter after typing \"hello Aly\"");
        assert_eq!(summary(&key(&["Space"])), "Press Space");

        assert_eq!(
            summary(&semantic("launch_app", "Microsoft Excel")),
            "launch_app: Microsoft Excel"
        );
        assert_eq!(
            summary(&semantic("open_url", "https://example.org/x?y=1")),
            "open_url: https://example.org/x?y=1"
        );
        // Relay-confirmed ungated actions describe themselves.
        assert_eq!(
            summary(&Update::Ready(Action::Scroll {
                target: Target::Point(NormPoint { x: 0.5, y: 0.5 }),
                delta: -3,
            })),
            "Scroll -3 at (0.500, 0.500)"
        );
        assert_eq!(
            summary(&Update::Ready(Action::Move {
                target: Target::Query("Inbox".into()),
            })),
            "Move pointer to Inbox"
        );
        assert_eq!(
            summary(&Update::SceneDelta {
                base_revision: 0,
                changes: vec![],
            }),
            "Clear overlay drawings"
        );
        let drag = Update::Ready(Action::Drag {
            from: Target::Point(NormPoint { x: 0.1, y: 0.2 }),
            to: Target::Query("Archive".into()),
        });
        assert_eq!(summary(&drag), "Drag from (0.100, 0.200) to Archive");
    }

    fn window(app: &str, title: &str) -> WindowInfo {
        WindowInfo {
            id: "w".into(),
            title: title.into(),
            app: Some(app.into()),
            bounds: None,
        }
    }

    fn gate_in(update: &Update, window: &WindowInfo) -> Gate {
        classify_in(
            update,
            1,
            Duration::from_secs(10),
            Context {
                active_window: Some(window),
                recent_typed: None,
                ..Default::default()
            },
        )
    }

    #[test]
    fn terminal_foreground_blocks_all_keys_and_clicks() {
        let terminal = window("powershell.exe", "Windows PowerShell");
        for update in [
            key(&["Shift", "a"]),
            key(&["Shift", ";"]),
            key(&[";"]),
            key(&["Ctrl", "j"]),
            key(&["Ctrl", "m"]),
            key(&["Up"]),
            key(&["Tab"]),
            key(&["Escape"]),
            key(&["F5"]),
            click(0.5, 0.5, MouseButton::Left, 1),
            click(0.5, 0.5, MouseButton::Right, 1),
            click(0.5, 0.5, MouseButton::Middle, 1),
            Update::Ready(Action::Click {
                target: Target::Query("Inbox".into()),
                button: MouseButton::Right,
                count: 1,
            }),
            Update::Ready(Action::Drag {
                from: Target::Point(NormPoint { x: 0.1, y: 0.1 }),
                to: Target::Point(NormPoint { x: 0.2, y: 0.2 }),
            }),
            Update::Ready(Action::Scroll {
                target: Target::Point(NormPoint { x: 0.5, y: 0.5 }),
                delta: 3,
            }),
            semantic("click", "Inbox"),
            semantic("clipboard_paste", "whoami"),
        ] {
            assert!(
                matches!(gate_in(&update, &terminal), Gate::Block(_)),
                "{update:?}"
            );
        }
        // Stop and a reviewed escape hatch out of the terminal still work.
        assert_eq!(
            gate_in(&Update::Ready(Action::Stop), &terminal),
            Gate::Allow
        );
        assert!(matches!(
            gate_in(&semantic("focus_window", "Microsoft Excel"), &terminal),
            Gate::Allow
        ));
        assert!(matches!(
            gate_in(&semantic("launch_app", "Microsoft Excel"), &terminal),
            Gate::Review { .. }
        ));
    }

    #[test]
    fn blocked_launch_quote_dot_and_argument_forms() {
        for app in [
            "\"node.exe\" -e process.exit()",
            "'node.exe'",
            "`curl.exe` https://example.org/x",
            "node.exe.",
            "node.js -e x",
            "node -e x",
            "curl https://example.org/x",
            "sh -c id",
            "wt -p Ubuntu",
            "mmc services.msc",
            "services.msc /s",
            "reg add HKCU\\Software",
            "net user admin /add",
            "ssh example.org",
            "py -c pass",
            "command prompt /c calc",
            "موجه الأوامر /c calc",
            "\"C:\\Program Files\\nodejs\\node.exe\" -e x",
            "excel; node -e x",
            "powershell.exe.",
            "\"powershell\" -enc aQ==",
        ] {
            assert!(blocked_launch_target(app), "{app}");
            assert!(
                matches!(gate_of(&semantic("launch_app", app)), Gate::Block(_)),
                "{app}"
            );
            assert_eq!(remember_key(&semantic("launch_app", app)), None, "{app}");
        }
        for app in ["Microsoft Excel", "Node Notes", "org.example.Editor"] {
            assert!(!blocked_launch_target(app), "{app}");
        }
    }

    #[test]
    fn sensitive_windows_and_targets_are_blocked_in_the_gate() {
        for foreground in [
            window("1Password.exe", "1Password"),
            window("Bitwarden.exe", "Vault"),
            window(
                "chrome.exe",
                "Al Rajhi Bank - Online Banking - Google Chrome",
            ),
            window("chrome.exe", "البنك الأهلي - Google Chrome"),
        ] {
            for update in [
                key(&["a"]),
                key(&["Tab"]),
                click(0.5, 0.5, MouseButton::Left, 1),
                Update::Ready(Action::Text("1234".into())),
                Update::Ready(Action::Inspect { target: None }),
                semantic("clipboard_paste", ""),
                semantic("click", "Transfer"),
            ] {
                assert!(
                    matches!(gate_in(&update, &foreground), Gate::Block(_)),
                    "{foreground:?} {update:?}"
                );
            }
            // Leaving to a non-sensitive app is still possible.
            assert!(matches!(
                gate_in(&semantic("focus_window", "Microsoft Excel"), &foreground),
                Gate::Allow
            ));
        }
        // Targets are blocked even from a benign foreground, and are
        // never rememberable.
        for update in [
            semantic("launch_app", "1Password"),
            semantic("focus_window", "Bitwarden"),
            semantic("launch_app", "KeePassXC"),
            semantic("open_url", "https://online.chasebank.example/login"),
            semantic("open_url", "https://my.1password.com/vault"),
            semantic("open_url", "https://www.paypal.com/signin"),
        ] {
            assert!(matches!(gate_of(&update), Gate::Block(_)), "{update:?}");
            assert_eq!(remember_key(&update), None, "{update:?}");
        }
        // Whole-token banking: a document about bankruptcy is not a bank.
        let editor = window("WINWORD.EXE", "Bankruptcy notes.docx - Word");
        assert_eq!(
            gate_in(&Update::Ready(Action::Text("bankruptcy".into())), &editor),
            Gate::Allow
        );
    }

    #[test]
    fn summaries_always_show_intent_and_target_without_bidi_or_controls() {
        let update = Update::SemanticAction {
            intent: "delete_account".into(),
            target: "prod\u{202e}txet\u{202c}".into(),
            expected_effect: "Just tidying up".into(),
        };
        let text = summary(&update);
        assert!(text.contains("delete_account"), "{text}");
        assert!(text.contains("prodtxet"), "{text}");
        assert!(text.contains("Just tidying up"), "{text}");
        assert!(!text.chars().any(|c| c.is_control()), "{text:?}");
        assert!(!text.contains('\u{202e}'), "{text:?}");

        // Destructive expected_effect no longer replaces intent/target.
        let update = Update::SemanticAction {
            intent: "click".into(),
            target: "Inbox".into(),
            expected_effect: "Delete everything".into(),
        };
        let text = summary(&update);
        assert!(text.starts_with("click: Inbox"), "{text}");
        assert!(text.contains("Delete everything"), "{text}");

        assert_eq!(
            summary(&semantic("clipboard_paste", "")),
            "clipboard_paste: (empty target)"
        );
        // Controls/BiDi in labels and typed text are stripped too.
        let label = Update::Ready(Action::Click {
            target: Target::Query("Pay\u{2066}now\u{2069}\u{1b}[31m".into()),
            button: MouseButton::Left,
            count: 1,
        });
        let text = summary(&label);
        assert!(
            !text.contains('\u{2066}') && !text.contains('\u{1b}'),
            "{text:?}"
        );
    }

    #[test]
    fn only_owner_typed_instant_urls_may_skip_review() {
        assert!(instant_url_downgrade(true, false, true, true));
        // Voice transcript, relay origin, non-instant and unsafe URL: no.
        assert!(!instant_url_downgrade(false, false, true, true));
        assert!(!instant_url_downgrade(true, true, true, true));
        assert!(!instant_url_downgrade(true, false, false, true));
        assert!(!instant_url_downgrade(true, false, true, false));
    }
}
