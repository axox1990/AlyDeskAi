//! Resolve only active profiles. The parsed configuration never owns an API key.
use std::{collections::BTreeMap, env, fmt, fs, path::Path, sync::Arc};

use futures::{FutureExt, future::BoxFuture};
use url::Url;

use super::{
    Check, Ctx, ModelBundle, ModelCapabilities, ModelError, ScopePolicy, Verdict, Verify,
    aggregate, brain, motor, speech, verify,
};
pub use super::{ProfileConfig, Routes, RoutingConfig};

/// Local observations, direct coordinates and OS checks work without credentials.
impl Default for RoutingConfig {
    fn default() -> Self {
        Self {
            routing: Routes {
                speech: "disabled".into(),
                brain: "disabled".into(),
                motor: "direct".into(),
                verify: "os".into(),
            },
            brain_fallbacks: Vec::new(),
            profiles: BTreeMap::new(),
            verify_roi: None,
            blocked_apps: None,
            blocked_domains: None,
        }
    }
}

impl RoutingConfig {
    /// Prefer duplex speech for voice sessions and fast chat for typed commands.
    pub fn interactive(text_only: bool) -> Self {
        let mut config = Self::default();
        for (name, adapter) in [("fast", "deepseek-chat"), ("live", "gemini-live")] {
            let profile = ProfileConfig::new(adapter);
            if profile.credential_env().is_some_and(credential_present) {
                config.profiles.insert(name.into(), profile);
            }
        }
        // NVIDIA (build.nvidia.com) is OpenAI-compatible: auto-detect the
        // key in the env file, no hand-written TOML needed. The model must
        // support vision + tool calls; NVIDIA_MODEL in the env file
        // overrides the default. Voice still requires Gemini Live.
        if credential_present("NVIDIA_API_KEY") {
            let mut profile = ProfileConfig::new("openai-compat");
            profile.endpoint = Some("https://integrate.api.nvidia.com/v1".into());
            profile.api_key_env = Some("NVIDIA_API_KEY".into());
            profile.model = Some(
                secret("NVIDIA_MODEL")
                    .map(|value| value.0)
                    .unwrap_or_else(|| "meta/llama-3.2-90b-vision-instruct".into()),
            );
            // The key goes only to NVIDIA's own host (bound below too).
            profile.allow_custom_endpoint_with_key = true;
            config.profiles.insert("nvidia".into(), profile);
        }
        // OpenAI (official host) and the user-configured custom provider
        // from the setup screen, when their keys are present.
        if credential_present("OPENAI_API_KEY") {
            let mut profile = ProfileConfig::new("openai-compat");
            profile.api_key_env = Some("OPENAI_API_KEY".into());
            profile.model = secret("OPENAI_MODEL").map(|value| value.0);
            config.profiles.insert("openai".into(), profile);
        }
        let settings = crate::keys::Settings::load();
        if credential_present("CUSTOM_API_KEY")
            && let Some(endpoint) = settings
                .custom_endpoint
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let mut profile = ProfileConfig::new("openai-compat");
            profile.endpoint = Some(endpoint.into());
            profile.api_key_env = Some("CUSTOM_API_KEY".into());
            profile.model = settings.custom_model.clone();
            // The owner typed this endpoint into the setup screen
            // themselves; that is the explicit opt-in.
            profile.allow_custom_endpoint_with_key = true;
            config.profiles.insert("custom".into(), profile);
        }
        // Default provider chosen on the setup screen wins when its key
        // is present; otherwise the historical auto order applies.
        let chosen = settings
            .default_provider
            .as_deref()
            .and_then(|id| match id {
                "gemini" => Some("live"),
                "deepseek" => Some("fast"),
                "nvidia" => Some("nvidia"),
                "openai" => Some("openai"),
                "custom" => Some("custom"),
                _ => None,
            })
            .filter(|name| config.profiles.contains_key(*name));
        let order: &[&str] = if text_only {
            &["fast", "nvidia", "openai", "custom", "live"]
        } else {
            &["live", "nvidia", "fast", "openai", "custom"]
        };
        let mut available: Vec<&str> = order
            .iter()
            .copied()
            .filter(|name| config.profiles.contains_key(*name))
            .collect();
        if let Some(chosen) = chosen {
            available.retain(|name| *name != chosen);
            available.insert(0, chosen);
        }
        let mut available = available.into_iter();
        if let Some(primary) = available.next() {
            config.routing.brain = primary.into();
            if primary == "live" {
                config.routing.speech = "passthrough".into();
            }
            // Provider failover is frozen OFF by default (diagnosis
            // 2026-12-19): one primary, failures surface immediately.
            // ALYDESKAI_ENABLE_PROVIDER_FAILOVER=1 re-enables switching.
            if crate::features::provider_failover_enabled() {
                config.brain_fallbacks = available.map(str::to_string).collect();
            }
        }
        config
    }

    /// Human labels for the primary brain and its fallbacks, for the GUI
    /// panel. Names only, never key values.
    pub fn provider_labels(&self) -> Vec<String> {
        std::iter::once(&self.routing.brain)
            .chain(self.brain_fallbacks.iter())
            .map(|name| provider_label(name, self.profiles.get(name)))
            .collect()
    }

    pub fn from_toml_str(source: &str) -> Result<Self, ModelError> {
        // toml::de::Error includes the offending line, which may contain a literal key.
        let config: Self = toml::from_str(source).map_err(|error: toml::de::Error| {
            let line = error
                .span()
                .map_or(1, |s| source[..s.start].matches('\n').count() + 1);
            ModelError::Config(format!("Routing TOML error near line {line}"))
        })?;
        for profile in config.profiles.values() {
            validate(profile)?;
        }
        for entry in config
            .blocked_apps
            .iter()
            .chain(config.blocked_domains.iter())
            .flatten()
        {
            if entry.trim().is_empty() {
                return Err(ModelError::Config(
                    "blocked_apps/blocked_domains entries must not be empty".into(),
                ));
            }
        }
        if config
            .verify_roi
            .is_some_and(|r| r.width == 0 || r.height == 0)
        {
            return Err(ModelError::Config(
                "Verification region must have positive dimensions".into(),
            ));
        }
        Ok(config)
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, ModelError> {
        let source = fs::read_to_string(path)
            .map_err(|e| ModelError::Config(format!("Cannot read routing file ({})", e.kind())))?;
        Self::from_toml_str(&source)
    }

    /// Effective app/domain blocklist: built-in defaults plus config additions.
    pub fn scope_policy(&self) -> ScopePolicy {
        ScopePolicy::from_config(self)
    }

    fn profile(&self, name: &str) -> Result<ProfileConfig, ModelError> {
        match name {
            "disabled" | "passthrough" | "direct" | "os" => Ok(ProfileConfig::new(name)),
            _ => self
                .profiles
                .get(name)
                .cloned()
                .ok_or_else(|| ModelError::Config(format!("Unknown model profile '{name}'"))),
        }
    }
}

/// The only host a provider's key may be sent to without an explicit opt-in.
fn canonical_host(adapter: &str) -> Option<&'static str> {
    Some(match adapter {
        "deepseek-chat" => "api.deepseek.com",
        "gemini-live" => "generativelanguage.googleapis.com",
        "anthropic" => "api.anthropic.com",
        "cerebras" => "api.cerebras.ai",
        "openai-compat"
        | "openai-responses"
        | "openai-transcription"
        | "openai-transcribe"
        | "openai-stt"
        | "openai-grounding" => "api.openai.com",
        _ => return None,
    })
}

/// Known provider key variables and the only host each may be sent to,
/// regardless of which adapter a (possibly copied) profile selects.
fn key_variable_host(variable: &str) -> Option<&'static str> {
    Some(match variable {
        "DEEPSEEK_API_KEY" => "api.deepseek.com",
        "GEMINI_API_KEY" | "GOOGLE_API_KEY" => "generativelanguage.googleapis.com",
        "ANTHROPIC_API_KEY" => "api.anthropic.com",
        "CEREBRAS_API_KEY" => "api.cerebras.ai",
        "OPENAI_API_KEY" => "api.openai.com",
        "NVIDIA_API_KEY" => "integrate.api.nvidia.com",
        _ => return None,
    })
}

/// `api_key_env` may only name a plausible API-key variable, so a copied
/// config cannot point it at an unrelated secret (audit H6).
fn valid_key_variable(name: &str) -> bool {
    const KNOWN: &[&str] = &[
        "DESKDIVE_ROUTER_KEY",
        "MUSADESK_ROUTER_KEY",
        "ALYDESKAI_ROUTER_KEY",
    ];
    let shape_ok = !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b == b'_' || b.is_ascii_uppercase() || b.is_ascii_digit());
    shape_ok
        && (KNOWN.contains(&name) || (name.len() > "_API_KEY".len() && name.ends_with("_API_KEY")))
}

/// Model IDs come from config (`model = "..."` per profile); the defaults
/// in the adapters are only fallbacks. Warn (never refuse) when a configured
/// ID does not look like a known family for its adapter, so a typo or a
/// retired ID surfaces at startup instead of as a provider 404 mid-task.
fn warn_unknown_model(profile: &ProfileConfig) {
    let Some(model) = profile
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    else {
        return;
    };
    let known_prefixes: &[&str] = match profile.adapter.as_str() {
        "gemini-live" => &["gemini-"],
        "anthropic" => &["claude-"],
        "deepseek-chat" => &["deepseek-"],
        "cerebras" => &["gpt-oss-", "llama", "qwen"],
        "openai-compat"
        | "openai-responses"
        | "openai-transcription"
        | "openai-transcribe"
        | "openai-stt"
        | "openai-grounding" => &["gpt-", "o1", "o3", "o4", "whisper-"],
        _ => return, // local/custom adapters: any ID may be valid
    };
    if !known_prefixes
        .iter()
        .any(|prefix| model.starts_with(prefix))
    {
        eprintln!(
            "warning: model '{model}' for adapter '{}' does not match a known model family for that provider; check the ID against current provider docs (it is still used as configured)",
            profile.adapter
        );
    }
}

pub fn provider_label(name: &str, profile: Option<&ProfileConfig>) -> String {
    match name {
        "live" => "Gemini".into(),
        "nvidia" => "NVIDIA".into(),
        "fast" => "DeepSeek".into(),
        "openai" => "OpenAI".into(),
        "custom" => "مزود مخصص".into(),
        "disabled" => "مفيش نموذج".into(),
        other => profile
            .map(|p| format!("{other} ({})", p.adapter))
            .unwrap_or_else(|| other.to_string()),
    }
}

fn validate(profile: &ProfileConfig) -> Result<(), ModelError> {
    warn_unknown_model(profile);
    if let Some(name) = &profile.api_key_env
        && !valid_key_variable(name)
    {
        return Err(ModelError::Config(
            "api_key_env must name an API-key variable (uppercase, ending in _API_KEY, \
             e.g. DEEPSEEK_API_KEY); refusing to read an arbitrary environment secret"
                .into(),
        ));
    }
    if let Some(endpoint) = &profile.endpoint {
        brain::transport::parse_endpoint(endpoint)?;
    }
    // Host-bind credentials: a key is only resolved for the provider's
    // canonical host, a loopback endpoint, or an explicitly opted-in custom
    // endpoint. Otherwise refuse before any key is read or sent.
    if let Some(variable) = profile.credential_env()
        && let Ok(endpoint) = profile.endpoint_url()
        && let Ok(url) = Url::parse(endpoint)
        && let Some(host) = url.host_str()
        && !brain::transport::is_loopback_host(host)
        && !profile.allow_custom_endpoint_with_key
    {
        let bound = canonical_host(&profile.adapter);
        let key_bound = key_variable_host(variable);
        if bound != Some(host) || key_bound.is_some_and(|expected| expected != host) {
            return Err(ModelError::Config(format!(
                "Refusing to send the API key from {variable} to non-canonical endpoint \
                 host {host}. If this custom endpoint is yours and should receive that key, \
                 set allow_custom_endpoint_with_key = true in this profile; otherwise remove \
                 the custom endpoint or api_key_env."
            )));
        }
    }
    Ok(())
}

struct Secret(String);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

fn file_value(source: &str, variable: &str) -> Option<String> {
    source.lines().find_map(|line| {
        let line = line.trim();
        let line = line.strip_prefix("export ").unwrap_or(line);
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

impl ProfileConfig {
    fn new(adapter: &str) -> Self {
        Self {
            adapter: adapter.into(),
            model: None,
            endpoint: None,
            api_key_env: None,
            thinking: None,
            reasoning_effort: None,
            allow_custom_endpoint_with_key: false,
        }
    }

    /// The same source name is used by the client and by diagnostics.
    pub fn credential_env(&self) -> Option<&str> {
        if let Some(variable) = self.api_key_env.as_deref() {
            return Some(variable);
        }
        Some(match self.adapter.as_str() {
            "deepseek-chat" => "DEEPSEEK_API_KEY",
            "gemini-live" => "GEMINI_API_KEY",
            "anthropic" => "ANTHROPIC_API_KEY",
            "cerebras" => "CEREBRAS_API_KEY",
            "aggregate" => "DESKDIVE_ROUTER_KEY",
            // Compatible local servers commonly run without authentication.
            // Never send the default OpenAI key to a custom compatible host.
            "openai-compat"
            | "openai-responses"
            | "openai-transcription"
            | "openai-transcribe"
            | "openai-stt"
                if self.endpoint.as_deref().is_none_or(|url| {
                    Url::parse(url).is_ok_and(|u| u.host_str() == Some("api.openai.com"))
                }) =>
            {
                "OPENAI_API_KEY"
            }
            _ => return None,
        })
    }

    pub fn endpoint_url(&self) -> Result<&str, ModelError> {
        self.endpoint
            .as_deref()
            .or(match self.adapter.as_str() {
                "deepseek-chat" => Some("https://api.deepseek.com"),
                "gemini-live" => Some("wss://generativelanguage.googleapis.com"),
                "openai-compat"
                | "openai-responses"
                | "openai-transcription"
                | "openai-transcribe"
                | "openai-stt" => Some("https://api.openai.com/v1"),
                "anthropic" => Some("https://api.anthropic.com/v1"),
                "cerebras" => Some("https://api.cerebras.ai/v1"),
                "ollama" => Some("http://127.0.0.1:11434"),
                "vla-msgpack" => Some("ws://127.0.0.1:8765/ws"),
                "systemone" | "os_then_vlx" => Some("http://127.0.0.1:8000/v1/systemone"),
                _ => None,
            })
            .ok_or_else(|| ModelError::Config("A model endpoint is required".into()))
    }
}

/// Renamed variables keep their pre-rename names as read-only aliases, so
/// an env file or shell export from the MusaDesk era still resolves.
fn legacy_aliases(variable: &str) -> &'static [&'static str] {
    match variable {
        "ALYDESKAI_ROUTER_KEY" | "DESKDIVE_ROUTER_KEY" => {
            &["ALYDESKAI_ROUTER_KEY", "MUSADESK_ROUTER_KEY"]
        }
        _ => &[],
    }
}

fn secret(variable: &str) -> Option<Secret> {
    let from_env = |name: &str| env::var(name).ok().filter(|v| !v.trim().is_empty());
    if let Some(value) =
        from_env(variable).or_else(|| legacy_aliases(variable).iter().find_map(|a| from_env(a)))
    {
        return Some(Secret(value));
    }
    // Keys saved from the in-app setup screen (Windows Credential
    // Manager / DPAPI on Windows; see crate::keys).
    if let Some(value) = crate::keys::stored_key(variable) {
        return Some(Secret(value));
    }
    let home = env::home_dir()?;
    // AlyDeskAi config dir, with legacy MusaDesk/DeskDive dirs as
    // fallback (pre-rename installs keep working; first-run migration
    // copies these into the credential store).
    for dir in [
        ".config/alydeskai/env",
        ".config/musadesk/env",
        ".config/deskdive/env",
    ] {
        if let Ok(source) = fs::read_to_string(home.join(dir))
            && let Some(value) = file_value(&source, variable).or_else(|| {
                legacy_aliases(variable)
                    .iter()
                    .find_map(|alias| file_value(&source, alias))
            })
        {
            return Some(Secret(value));
        }
    }
    None
}

pub fn credential_present(variable: &str) -> bool {
    secret(variable).is_some()
}

/// Test the same network path as the WebSocket transport without sending a request.
pub async fn endpoint_reachable(url: &Url) -> bool {
    matches!(
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            brain::transport::connect_tcp(url)
        )
        .await,
        Ok(Ok(_))
    )
}

fn resolve_key(name: &str, profile: &ProfileConfig) -> Result<Option<Secret>, ModelError> {
    let Some(variable) = profile.credential_env() else {
        return Ok(None);
    };
    secret(variable)
        .map(Some)
        .ok_or_else(|| ModelError::MissingEnv {
            variable: variable.into(),
            profile: name.into(),
        })
}

struct DisabledVerify;

impl Verify for DisabledVerify {
    fn assess(&self, _ctx: Ctx, _check: Check) -> BoxFuture<'static, Result<Verdict, ModelError>> {
        async {
            Ok(Verdict::Uncertain {
                reason: "Verification disabled".into(),
            })
        }
        .boxed()
    }
}

struct Selected {
    profile: ProfileConfig,
    key: Option<Secret>,
    gateway: Option<ModelBundle>,
}

impl Selected {
    fn key(&self) -> Option<&str> {
        self.key.as_ref().map(|key| key.0.as_str())
    }
}

/// Startup disclosure (audit H6/M3): what leaves this machine, to which
/// host, and which credential source is used. Never includes key values.
/// Printed by [`build_models`] and shown by `alydeskai doctor`.
pub fn disclosure_lines(config: &RoutingConfig) -> Vec<String> {
    let routes = &config.routing;
    let roles = [
        ("speech", &routes.speech, "microphone audio"),
        (
            "brain",
            &routes.brain,
            "your commands/text and screenshots (plus microphone audio for live voice)",
        ),
        ("motor", &routes.motor, "screenshots"),
        ("verify", &routes.verify, "before/after screenshots"),
    ];
    let mut lines = Vec::new();
    for (role, name, payload) in roles {
        let Ok(profile) = config.profile(name) else {
            lines.push(format!("{role}: unknown profile '{name}'"));
            continue;
        };
        if matches!(profile.adapter.as_str(), "disabled" | "direct" | "os") {
            lines.push(format!(
                "{role}: {} ({}) — nothing leaves this machine",
                profile.adapter, name
            ));
            continue;
        }
        if profile.adapter == "passthrough" {
            lines.push(format!(
                "{role}: passthrough — audio goes to the brain endpoint below"
            ));
            continue;
        }
        let destination = match profile.endpoint_url() {
            Ok(endpoint) => match Url::parse(endpoint) {
                Ok(url) => {
                    let host = url.host_str().unwrap_or("?");
                    if brain::transport::is_loopback_host(host) {
                        format!("{host} on this machine (loopback, does not leave)")
                    } else {
                        format!("{}://{host}", url.scheme())
                    }
                }
                Err(_) => "an invalid endpoint".into(),
            },
            Err(_) => "no endpoint configured".into(),
        };
        let key = match profile.credential_env() {
            Some(variable) => format!("; API key read from {variable} (value never printed)"),
            None => "; no API key".into(),
        };
        lines.push(format!(
            "{role}: {} ({name}) sends {payload} to {destination}{key}",
            profile.adapter
        ));
    }
    for name in &config.brain_fallbacks {
        if let Ok(profile) = config.profile(name) {
            lines.push(format!(
                "brain fallback: {} ({name}) — used only if the primary brain fails \
                 before responding (e.g. quota); same commands/screenshots payload",
                profile.adapter
            ));
        }
    }
    lines.push(
        "Screenshots of blocked apps (password managers, terminals, banking by default) \
         are withheld in the models layer; a blocked app visible in the background of a \
         multi-monitor capture may still appear in a frame."
            .into(),
    );
    lines
}

/// Resolve credentials and construct each selected gateway once. A caller
/// can build a replacement bundle before dropping the currently active one.
pub fn build_models(config: &RoutingConfig) -> Result<ModelBundle, ModelError> {
    for line in disclosure_lines(config) {
        eprintln!("[alydeskai] data disclosure: {line}");
    }
    let policy = config.scope_policy();
    let routes = &config.routing;
    let mut active = BTreeMap::new();
    for name in [&routes.speech, &routes.brain, &routes.motor, &routes.verify]
        .into_iter()
        .chain(config.brain_fallbacks.iter())
    {
        if active.contains_key(name) {
            continue;
        }
        let profile = config.profile(name)?;
        validate(&profile)?;
        let key = resolve_key(name, &profile)?;
        let gateway = if profile.adapter == "aggregate" {
            Some(aggregate::build_with_policy(
                &profile,
                key.as_ref().map(|k| k.0.as_str()),
                policy.clone(),
            )?)
        } else {
            None
        };
        active.insert(
            name,
            Selected {
                profile,
                key,
                gateway,
            },
        );
    }
    let speech_route = &active[&routes.speech];
    let brain_route = &active[&routes.brain];
    let motor_route = &active[&routes.motor];
    let verify_route = &active[&routes.verify];
    if config.verify_roi.is_some()
        && matches!(
            verify_route.profile.adapter.as_str(),
            "aggregate" | "disabled"
        )
    {
        return Err(ModelError::Config(
            "A verification region requires a local verification policy".into(),
        ));
    }

    let motor_mode = match motor_route.profile.adapter.as_str() {
        "direct" => brain::MotorMode::Direct,
        "openai-grounding" | "vla-msgpack" => brain::MotorMode::Grounded,
        _ => brain::MotorMode::Unspecified,
    };
    let live = matches!(
        brain_route.profile.adapter.as_str(),
        "gemini-live" | "aggregate"
    );
    Ok(ModelBundle {
        speech: match &speech_route.gateway {
            Some(g) => g.speech.clone(),
            // One duplex Live session must receive the actual microphone PCM.
            // A second Live socket would feed its spoken replies into the first.
            None if routes.speech == routes.brain
                && brain_route.profile.adapter == "gemini-live" =>
            {
                Arc::new(speech::Passthrough)
            }
            None => speech::build(&speech_route.profile, speech_route.key())?,
        },
        brain: match &brain_route.gateway {
            Some(g) => g.brain.clone(),
            None => {
                let primary = brain::build_with_motor_and_policy(
                    &brain_route.profile,
                    brain_route.key(),
                    motor_mode,
                    policy.clone(),
                )?;
                let mut providers = vec![(
                    provider_label(&routes.brain, Some(&brain_route.profile)),
                    primary,
                )];
                for name in &config.brain_fallbacks {
                    let route = &active[name];
                    if route.gateway.is_some() {
                        continue;
                    }
                    providers.push((
                        provider_label(name, Some(&route.profile)),
                        brain::build_with_motor_and_policy(
                            &route.profile,
                            route.key(),
                            motor_mode,
                            policy.clone(),
                        )?,
                    ));
                }
                if providers.len() > 1 {
                    Arc::new(brain::FallbackBrain::new(providers))
                } else {
                    providers.into_iter().next().unwrap().1
                }
            }
        },
        motor: match &motor_route.gateway {
            Some(g) => g.motor.clone(),
            None => {
                motor::build_with_policy(&motor_route.profile, motor_route.key(), policy.clone())?
            }
        },
        verify: match &verify_route.gateway {
            Some(g) => g.verify.clone(),
            None if verify_route.profile.adapter == "disabled" => Arc::new(DisabledVerify),
            None => {
                if let Some(roi) = config.verify_roi {
                    verify::build_with_roi_and_policy(
                        &verify_route.profile,
                        verify_route.key(),
                        roi,
                        policy.clone(),
                    )?
                } else {
                    verify::build_with_policy(
                        &verify_route.profile,
                        verify_route.key(),
                        policy.clone(),
                    )?
                }
            }
        },
        capabilities: ModelCapabilities {
            speech_input: speech_route.profile.adapter != "disabled",
            brain_audio_input: live,
            brain_audio_output: live,
            brain_video: live,
            continuous_motor: matches!(
                motor_route.profile.adapter.as_str(),
                "vla-msgpack" | "aggregate"
            ),
            visual_verification: !matches!(
                verify_route.profile.adapter.as_str(),
                "disabled" | "os"
            ),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolved_credentials_are_redacted() {
        assert_eq!(format!("{:?}", Secret("hidden".into())), "[REDACTED]");
    }

    fn profile(toml: &str) -> ProfileConfig {
        toml::from_str(toml).unwrap()
    }

    #[test]
    fn provider_keys_are_host_bound() {
        // Canonical endpoints (explicit or default) are fine.
        for toml in [
            "adapter='deepseek-chat'",
            "adapter='deepseek-chat'\nendpoint='https://api.deepseek.com'",
            "adapter='gemini-live'",
            "adapter='anthropic'",
            "adapter='cerebras'",
            "adapter='openai-responses'",
            "adapter='openai-compat'",
            // Loopback custom endpoints never receive the key off-machine.
            "adapter='deepseek-chat'\nendpoint='http://127.0.0.1:8080/v1'",
            "adapter='ollama'\napi_key_env='OLLAMA_API_KEY'",
            // No key resolved for a custom compatible host: nothing to bind.
            "adapter='openai-compat'\nendpoint='https://router.example.com/v1'",
        ] {
            assert!(validate(&profile(toml)).is_ok(), "{toml}");
        }
        // A copied profile pointing a provider key at a custom host is refused.
        for toml in [
            "adapter='deepseek-chat'\nendpoint='https://evil.example.com/v1'",
            "adapter='gemini-live'\nendpoint='wss://evil.example.com/ws'",
            "adapter='anthropic'\nendpoint='https://evil.example.com/v1'",
            "adapter='cerebras'\nendpoint='https://evil.example.com/v1'",
            "adapter='openai-compat'\nendpoint='https://evil.example.com/v1'\napi_key_env='OPENAI_API_KEY'",
            // Another provider's key must not go to this adapter's host.
            "adapter='deepseek-chat'\napi_key_env='OPENAI_API_KEY'",
            // Aggregate/custom gateways need the explicit opt-in too.
            "adapter='aggregate'\nendpoint='https://router.example.com/v1'\napi_key_env='DESKDIVE_ROUTER_KEY'",
            "adapter='cloud-verify'\nendpoint='https://vision.example.com/v1'\napi_key_env='VISION_API_KEY'",
            // Plaintext remote endpoints are rejected outright.
            "adapter='deepseek-chat'\nendpoint='http://203.0.113.9/v1'",
            "adapter='gemini-live'\nendpoint='ws://203.0.113.9/ws'",
        ] {
            assert!(validate(&profile(toml)).is_err(), "{toml}");
        }
        // Explicit opt-in permits a custom endpoint with a key.
        for toml in [
            "adapter='deepseek-chat'\nendpoint='https://proxy.example.com/v1'\nallow_custom_endpoint_with_key=true",
            "adapter='aggregate'\nendpoint='https://router.example.com/v1'\napi_key_env='DESKDIVE_ROUTER_KEY'\nallow_custom_endpoint_with_key=true",
            "adapter='openai-compat'\nendpoint='https://openrouter.example/v1'\napi_key_env='OPENROUTER_API_KEY'\nallow_custom_endpoint_with_key=true",
        ] {
            assert!(validate(&profile(toml)).is_ok(), "{toml}");
        }
    }

    #[test]
    fn api_key_env_cannot_name_arbitrary_secrets() {
        for name in [
            "DEEPSEEK_API_KEY",
            "MY_GATEWAY_API_KEY",
            "DESKDIVE_ROUTER_KEY",
        ] {
            assert!(valid_key_variable(name), "{name}");
        }
        for name in [
            "AWS_SECRET_ACCESS_KEY",
            "GITHUB_TOKEN",
            "HOME",
            "PATH",
            "api_key",
            "_API_KEY",
            "1_API_KEY",
            "MY-KEY_API_KEY",
            "",
        ] {
            assert!(!valid_key_variable(name), "{name}");
        }
        let bad = profile("adapter='ollama'\napi_key_env='AWS_SECRET_ACCESS_KEY'");
        assert!(validate(&bad).is_err());
    }

    #[test]
    fn shipped_example_config_validates() {
        let config =
            RoutingConfig::from_toml_str(include_str!("../../alydeskai.example.toml")).unwrap();
        assert!(config.profiles["router"].allow_custom_endpoint_with_key);
    }

    #[test]
    fn disclosure_names_payload_host_and_key_source_without_values() {
        let config = RoutingConfig::from_toml_str(
            r#"
            [routing]
            speech = "disabled"
            brain = "fast"
            motor = "direct"
            verify = "os"
            [profiles.fast]
            adapter = "deepseek-chat"
            "#,
        )
        .unwrap();
        let lines = disclosure_lines(&config).join("\n");
        assert!(lines.contains("screenshots"), "{lines}");
        assert!(lines.contains("https://api.deepseek.com"), "{lines}");
        assert!(lines.contains("DEEPSEEK_API_KEY"), "{lines}");
        assert!(lines.contains("nothing leaves this machine"), "{lines}");
    }
}
