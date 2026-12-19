//! API-key storage and first-run setup state.
//!
//! Keys entered on the in-app setup screen (first run, and the same
//! screen from Settings ⚙ in the bubble) are stored in the Windows
//! Credential Manager (DPAPI-backed, per-user) on Windows — never in a
//! plain-text env file and never in logs. On other platforms they go to
//! `~/.config/alydeskai/keys.env` with owner-only permissions (0600),
//! the same posture the relay identity file already uses.
//!
//! One-time migration: keys found in the legacy env files
//! (`~/.config/alydeskai/env`, `~/.config/musadesk/env`,
//! `~/.config/deskdive/env`) are copied into the credential store on
//! first run; the old files are left untouched as a backup and are
//! still read as a fallback by `models::routing`.
//!
//! Non-secret preferences (default provider, voice provider, custom
//! endpoint/model, setup/migration flags) live in
//! `~/.config/alydeskai/settings` as plain `key=value` lines.

use std::fs;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Gemini,
    Nvidia,
    DeepSeek,
    OpenAi,
    Custom,
}

impl Provider {
    pub const ALL: [Provider; 5] = [
        Provider::Gemini,
        Provider::Nvidia,
        Provider::DeepSeek,
        Provider::OpenAi,
        Provider::Custom,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Provider::Gemini => "gemini",
            Provider::Nvidia => "nvidia",
            Provider::DeepSeek => "deepseek",
            Provider::OpenAi => "openai",
            Provider::Custom => "custom",
        }
    }

    pub fn from_id(id: &str) -> Option<Provider> {
        Provider::ALL.into_iter().find(|p| p.id() == id)
    }

    pub fn label(self) -> &'static str {
        match self {
            Provider::Gemini => "Gemini",
            Provider::Nvidia => "NVIDIA",
            Provider::DeepSeek => "DeepSeek",
            Provider::OpenAi => "OpenAI",
            Provider::Custom => "مزود مخصص (Custom)",
        }
    }

    /// Environment variable this provider's key is also read from.
    pub fn env_var(self) -> &'static str {
        match self {
            Provider::Gemini => "GEMINI_API_KEY",
            Provider::Nvidia => "NVIDIA_API_KEY",
            Provider::DeepSeek => "DEEPSEEK_API_KEY",
            Provider::OpenAi => "OPENAI_API_KEY",
            Provider::Custom => "CUSTOM_API_KEY",
        }
    }

    pub fn from_env_var(var: &str) -> Option<Provider> {
        Provider::ALL.into_iter().find(|p| p.env_var() == var)
    }

    /// Voice (Gemini Live duplex) only works with Gemini.
    pub fn supports_voice(self) -> bool {
        matches!(self, Provider::Gemini)
    }

    /// URL + auth style for the harmless "test key" probe (list models).
    /// `custom_endpoint` is required only for `Provider::Custom`.
    pub fn test_probe(self, custom_endpoint: Option<&str>) -> Result<TestProbe, String> {
        let (url, bearer) = match self {
            Provider::Gemini => (
                "https://generativelanguage.googleapis.com/v1beta/models".to_string(),
                false,
            ),
            Provider::Nvidia => ("https://integrate.api.nvidia.com/v1/models".into(), true),
            Provider::DeepSeek => ("https://api.deepseek.com/models".into(), true),
            Provider::OpenAi => ("https://api.openai.com/v1/models".into(), true),
            Provider::Custom => {
                let base = custom_endpoint
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or("حط عنوان المزود المخصص الأول (endpoint)")?;
                let base = base.trim_end_matches('/');
                let loopback =
                    base.starts_with("http://127.0.0.1") || base.starts_with("http://localhost");
                if !base.starts_with("https://") && !loopback {
                    return Err("عنوان المزود المخصص لازم يكون https".into());
                }
                (format!("{base}/models"), true)
            }
        };
        Ok(TestProbe { url, bearer })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct TestProbe {
    pub url: String,
    /// true = `Authorization: Bearer <key>`; false = `x-goog-api-key`.
    pub bearer: bool,
}

/// Probe a key against the provider's models endpoint. Never logs or
/// returns the key; the result is a short Arabic status for the panel.
pub async fn test_key(
    provider: Provider,
    key: &str,
    custom_endpoint: Option<&str>,
) -> Result<String, String> {
    let key = key.trim();
    if key.is_empty() {
        return Err("المفتاح فاضي".into());
    }
    let probe = provider.test_probe(custom_endpoint)?;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| format!("مش قادر أجهز الاتصال: {e}"))?;
    let mut request = client.get(&probe.url);
    request = if probe.bearer {
        request.bearer_auth(key)
    } else {
        request.header("x-goog-api-key", key)
    };
    let response = request
        .send()
        .await
        .map_err(|e| format!("الاتصال فشل: {}", e.without_url()))?;
    let status = response.status();
    if status.is_success() {
        Ok(format!("المفتاح شغال ✅ ({})", provider.label()))
    } else if status.as_u16() == 401 || status.as_u16() == 403 {
        Err(format!(
            "المفتاح مرفوض من {} ({}): اتأكد إنه منسوخ صح ولسه ساري",
            provider.label(),
            status.as_u16()
        ))
    } else {
        Err(format!(
            "{} رد بـ {} — المفتاح مش متأكد منه",
            provider.label(),
            status.as_u16()
        ))
    }
}

// ---------------------------------------------------------------------------
// Paths and non-secret settings
// ---------------------------------------------------------------------------

pub fn config_dir() -> Option<PathBuf> {
    std::env::home_dir().map(|home| home.join(".config/alydeskai"))
}

/// Env files read for migration/fallback, newest name first.
pub fn legacy_env_files() -> Vec<PathBuf> {
    let Some(home) = std::env::home_dir() else {
        return Vec::new();
    };
    [
        ".config/alydeskai/env",
        ".config/musadesk/env",
        ".config/deskdive/env",
    ]
    .iter()
    .map(|rel| home.join(rel))
    .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    /// Provider id chosen as the default brain (None = auto order).
    pub default_provider: Option<String>,
    /// Provider id for voice; only Gemini supports voice today.
    pub voice_provider: Option<String>,
    pub custom_endpoint: Option<String>,
    pub custom_model: Option<String>,
    /// First-run setup screen was completed (or explicitly skipped).
    pub setup_done: bool,
    /// Legacy env-file keys were already copied into the store.
    pub migrated_env: bool,
}

impl Settings {
    pub fn parse(source: &str) -> Settings {
        let mut settings = Settings::default();
        for line in source.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            if value.is_empty() {
                continue;
            }
            match key.trim() {
                "default_provider" => settings.default_provider = Some(value.into()),
                "voice_provider" => settings.voice_provider = Some(value.into()),
                "custom_endpoint" => settings.custom_endpoint = Some(value.into()),
                "custom_model" => settings.custom_model = Some(value.into()),
                "setup_done" => settings.setup_done = value == "1",
                "migrated_env" => settings.migrated_env = value == "1",
                _ => {}
            }
        }
        settings
    }

    pub fn render(&self) -> String {
        let mut out = String::from(
            "# AlyDeskAi settings (no secrets here; keys live in the OS credential store)\n",
        );
        let mut push = |key: &str, value: &Option<String>| {
            if let Some(value) = value {
                out.push_str(&format!("{key}={value}\n"));
            }
        };
        push("default_provider", &self.default_provider);
        push("voice_provider", &self.voice_provider);
        push("custom_endpoint", &self.custom_endpoint);
        push("custom_model", &self.custom_model);
        out.push_str(&format!("setup_done={}\n", u8::from(self.setup_done)));
        out.push_str(&format!("migrated_env={}\n", u8::from(self.migrated_env)));
        out
    }

    pub fn load() -> Settings {
        config_dir()
            .and_then(|dir| fs::read_to_string(dir.join("settings")).ok())
            .map(|source| Settings::parse(&source))
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let dir = config_dir().ok_or("مش لاقي مجلد المستخدم")?;
        fs::create_dir_all(&dir).map_err(|e| format!("مش قادر أنشئ مجلد الإعدادات: {e}"))?;
        fs::write(dir.join("settings"), self.render())
            .map_err(|e| format!("مش قادر أحفظ الإعدادات: {e}"))
    }
}

// ---------------------------------------------------------------------------
// Credential store
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn target_name(provider: Provider) -> String {
    format!("AlyDeskAi/{}", provider.env_var())
}

/// Read a stored key by environment-variable name (routing entry point).
/// Returns `None` for unknown variables and when nothing is stored.
pub fn stored_key(env_var: &str) -> Option<String> {
    let provider = Provider::from_env_var(env_var)?;
    read_key(provider)
}

pub fn has_stored_key(provider: Provider) -> bool {
    read_key(provider).is_some_and(|key| !key.trim().is_empty())
}

pub fn store_key(provider: Provider, key: &str) -> Result<(), String> {
    let key = key.trim();
    if key.is_empty() {
        return Err("المفتاح فاضي".into());
    }
    write_key(provider, key)
}

pub fn delete_key(provider: Provider) -> Result<(), String> {
    remove_key(provider)
}

#[cfg(windows)]
fn read_key(provider: Provider) -> Option<String> {
    use windows_sys::Win32::Security::Credentials::{
        CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW,
    };
    let target: Vec<u16> = target_name(provider).encode_utf16().chain([0]).collect();
    let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
    let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) };
    if ok == 0 || credential.is_null() {
        return None;
    }
    let value = unsafe {
        let blob = std::slice::from_raw_parts(
            (*credential).CredentialBlob,
            (*credential).CredentialBlobSize as usize,
        );
        String::from_utf8(blob.to_vec()).ok()
    };
    unsafe { CredFree(credential.cast()) };
    value.filter(|key| !key.trim().is_empty())
}

#[cfg(windows)]
fn write_key(provider: Provider, key: &str) -> Result<(), String> {
    use windows_sys::Win32::Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredWriteW,
    };
    let mut target: Vec<u16> = target_name(provider).encode_utf16().chain([0]).collect();
    let mut user: Vec<u16> = "AlyDeskAi".encode_utf16().chain([0]).collect();
    let mut blob = key.as_bytes().to_vec();
    let credential = CREDENTIALW {
        Flags: 0,
        Type: CRED_TYPE_GENERIC,
        TargetName: target.as_mut_ptr(),
        Comment: std::ptr::null_mut(),
        LastWritten: Default::default(),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        AttributeCount: 0,
        Attributes: std::ptr::null_mut(),
        TargetAlias: std::ptr::null_mut(),
        UserName: user.as_mut_ptr(),
    };
    let ok = unsafe { CredWriteW(&credential, 0) };
    if ok == 0 {
        return Err(format!(
            "Windows Credential Manager رفض الحفظ (خطأ {})",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn remove_key(provider: Provider) -> Result<(), String> {
    use windows_sys::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CredDeleteW};
    let target: Vec<u16> = target_name(provider).encode_utf16().chain([0]).collect();
    let ok = unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
    if ok == 0 {
        // Not found is fine: deleting an absent key is a no-op.
        return Ok(());
    }
    Ok(())
}

#[cfg(not(windows))]
fn keys_file() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("keys.env"))
}

#[cfg(not(windows))]
fn read_keys_file() -> String {
    keys_file()
        .and_then(|path| fs::read_to_string(path).ok())
        .unwrap_or_default()
}

#[cfg(not(windows))]
fn env_file_value(source: &str, variable: &str) -> Option<String> {
    source.lines().find_map(|line| {
        let line = line.trim().strip_prefix("export ").unwrap_or(line.trim());
        let (key, value) = line.split_once('=')?;
        if key.trim() != variable {
            return None;
        }
        let value = value.trim();
        let value = match value.chars().next()? {
            quote @ ('"' | '\'') => value[1..].strip_suffix(quote)?,
            _ => value,
        };
        (!value.trim().is_empty()).then(|| value.to_owned())
    })
}

#[cfg(not(windows))]
fn read_key(provider: Provider) -> Option<String> {
    env_file_value(&read_keys_file(), provider.env_var())
}

#[cfg(not(windows))]
fn write_key(provider: Provider, key: &str) -> Result<(), String> {
    let path = keys_file().ok_or("مش لاقي مجلد المستخدم")?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("مش قادر أنشئ مجلد الإعدادات: {e}"))?;
    }
    let mut lines: Vec<String> = read_keys_file()
        .lines()
        .filter(|line| {
            line.split_once('=')
                .is_none_or(|(name, _)| name.trim() != provider.env_var())
        })
        .map(str::to_owned)
        .collect();
    lines.push(format!("{}={key}", provider.env_var()));
    fs::write(&path, lines.join("\n") + "\n").map_err(|e| format!("مش قادر أحفظ المفتاح: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

#[cfg(not(windows))]
fn remove_key(provider: Provider) -> Result<(), String> {
    let Some(path) = keys_file() else {
        return Ok(());
    };
    let lines: Vec<String> = read_keys_file()
        .lines()
        .filter(|line| {
            line.split_once('=')
                .is_none_or(|(name, _)| name.trim() != provider.env_var())
        })
        .map(str::to_owned)
        .collect();
    if path.exists() {
        fs::write(&path, lines.join("\n") + "\n")
            .map_err(|e| format!("مش قادر أمسح المفتاح: {e}"))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Migration + first-run detection
// ---------------------------------------------------------------------------

fn legacy_env_value(variable: &str) -> Option<String> {
    for path in legacy_env_files() {
        if let Ok(source) = fs::read_to_string(&path) {
            // Same tolerant parse as the non-Windows store.
            #[cfg(not(windows))]
            if let Some(value) = env_file_value(&source, variable) {
                return Some(value);
            }
            #[cfg(windows)]
            if let Some(value) = source.lines().find_map(|line| {
                let line = line.trim().strip_prefix("export ").unwrap_or(line.trim());
                let (key, value) = line.split_once('=')?;
                (key.trim() == variable && !value.trim().is_empty())
                    .then(|| value.trim().trim_matches(['"', '\'']).to_owned())
            }) {
                return Some(value);
            }
        }
    }
    None
}

/// Copy legacy env-file keys into the credential store, once. Returns
/// how many keys were migrated. Old files stay as a backup; values are
/// never logged.
pub fn migrate_legacy_env() -> usize {
    let mut settings = Settings::load();
    if settings.migrated_env {
        return 0;
    }
    let mut migrated = 0;
    for provider in Provider::ALL {
        if has_stored_key(provider) {
            continue;
        }
        if let Some(value) = legacy_env_value(provider.env_var())
            && store_key(provider, &value).is_ok()
        {
            migrated += 1;
        }
    }
    settings.migrated_env = true;
    let _ = settings.save();
    if migrated > 0 {
        crate::diag::log(&format!("keys_migrated_from_env count={migrated}"));
    }
    migrated
}

/// Any usable key anywhere (env var, credential store, legacy env file)?
pub fn any_key_present() -> bool {
    Provider::ALL.into_iter().any(|provider| {
        std::env::var(provider.env_var()).is_ok_and(|v| !v.trim().is_empty())
            || has_stored_key(provider)
            || legacy_env_value(provider.env_var()).is_some()
    })
}

/// Show the first-run setup screen: no key anywhere and setup was never
/// completed/skipped.
pub fn needs_first_run_setup() -> bool {
    !Settings::load().setup_done && !any_key_present()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_roundtrip_without_secrets() {
        let settings = Settings {
            default_provider: Some("gemini".into()),
            voice_provider: Some("gemini".into()),
            custom_endpoint: Some("https://router.example/v1".into()),
            custom_model: Some("some-model".into()),
            setup_done: true,
            migrated_env: true,
        };
        let rendered = settings.render();
        assert!(!rendered.contains("API_KEY"));
        assert_eq!(Settings::parse(&rendered), settings);
    }

    #[test]
    fn provider_mapping_and_voice_rule() {
        assert_eq!(
            Provider::from_env_var("NVIDIA_API_KEY"),
            Some(Provider::Nvidia)
        );
        assert_eq!(Provider::from_env_var("HOME"), None);
        assert!(Provider::Gemini.supports_voice());
        assert!(!Provider::Nvidia.supports_voice());
        assert_eq!(Provider::from_id("custom"), Some(Provider::Custom));
    }

    #[test]
    fn test_probes_are_https_and_host_bound() {
        for provider in Provider::ALL {
            let probe = provider
                .test_probe(Some("https://router.example/v1/"))
                .unwrap();
            assert!(probe.url.starts_with("https://"), "{}", probe.url);
            assert!(probe.url.ends_with("/models"));
        }
        assert!(!Provider::Gemini.test_probe(None).unwrap().bearer);
        assert!(Provider::Custom.test_probe(None).is_err());
        assert!(
            Provider::Custom
                .test_probe(Some("http://evil.example/v1"))
                .is_err()
        );
        assert!(
            Provider::Custom
                .test_probe(Some("http://127.0.0.1:11434/v1"))
                .is_ok()
        );
    }
}
