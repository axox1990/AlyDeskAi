//! Fixed native launchers only. Never pass model text to a command interpreter
//! or let a child inherit the MCP transport.
use std::process::Stdio;

use tokio::process::Command;
use url::Url;

use super::*;

pub(super) fn focused(observation: &Observation, target: &str) -> bool {
    observation.active_window.as_ref().is_some_and(|window| {
        !target.is_empty()
            && (window.id == target
                || window.title.eq_ignore_ascii_case(target)
                || window
                    .app
                    .as_deref()
                    .is_some_and(|app| app.eq_ignore_ascii_case(target)))
    })
}

pub(super) async fn launch(
    intent: &str,
    target: &str,
    owner_approved: bool,
) -> Result<(), ControlError> {
    let mut command = launcher(intent, target, owner_approved)?;
    let status = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status()
        .await
        .map_err(|err| DesktopError::Unavailable(err.to_string()))?;
    if !status.success() {
        return Err(DesktopError::Backend(format!("{intent} failed: {status}")).into());
    }
    Ok(())
}

fn launcher(intent: &str, target: &str, owner_approved: bool) -> Result<Command, ControlError> {
    if target.trim().is_empty()
        || target.trim().starts_with('-')
        || target.contains(char::is_control)
    {
        return Err(ControlError::InvalidRequest("Invalid native target".into()));
    }
    if intent == "open_url"
        && !Url::parse(target)
            .is_ok_and(|url| matches!(url.scheme(), "https" | "http") && url.has_host())
    {
        return Err(ControlError::InvalidRequest(
            "Expected an HTTP or HTTPS URL".into(),
        ));
    }
    if intent == "open_url_in_app" {
        let Some((app, url)) = target.split_once('\t') else {
            return Err(ControlError::InvalidRequest("Expected app and URL".into()));
        };
        if app.contains(['/', '\\'])
            || app.trim().is_empty()
            || !Url::parse(url)
                .is_ok_and(|u| matches!(u.scheme(), "https" | "http") && u.has_host())
        {
            return Err(ControlError::InvalidRequest(
                "Expected app and HTTP URL".into(),
            ));
        }
    }
    if intent == "launch_app" && target.contains(['/', '\\']) {
        return Err(ControlError::InvalidRequest(
            "Expected an application name".into(),
        ));
    }
    // Defense in depth: remote shell/admin launches are hard-blocked at
    // the gate and refused again here. The only way through is Aly's own
    // local owner command (owner_approved; no confirmation prompt since 2026-12-20),
    // which remote proposals can never obtain.
    if intent == "launch_app" && gate::blocked_launch_target(target) && !owner_approved {
        return Err(ControlError::InvalidRequest(
            "Blocked shell/admin app launch".into(),
        ));
    }
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    let mut command;
    #[cfg(target_os = "linux")]
    {
        command = match intent {
            "open_url" => Command::new("xdg-open"),
            "open_url_in_app" => {
                let (app, url) = target.split_once('\t').unwrap();
                let mut c = Command::new(app.to_ascii_lowercase());
                c.arg(url);
                for (name, _) in std::env::vars_os() {
                    let u = name.to_string_lossy().to_ascii_uppercase();
                    if u.contains("API_KEY")
                        || u.contains("SECRET")
                        || u.contains("TOKEN")
                        || u.contains("PASSWORD")
                    {
                        c.env_remove(&name);
                    }
                }
                return Ok(c);
            }
            "launch_app" => Command::new("gtk-launch"),
            "focus_window" => {
                let mut focus = Command::new("wmctrl");
                focus.arg("-a");
                focus
            }
            _ => return Err(ControlError::InvalidRequest("Unknown intent".into())),
        };
        command.arg(target);
    }
    #[cfg(target_os = "macos")]
    {
        command = Command::new("open");
        if intent == "open_url_in_app" {
            let (app, url) = target.split_once('\t').unwrap();
            command.arg("-a").arg(app).arg(url);
            for (name, _) in std::env::vars_os() {
                let u = name.to_string_lossy().to_ascii_uppercase();
                if u.contains("API_KEY")
                    || u.contains("SECRET")
                    || u.contains("TOKEN")
                    || u.contains("PASSWORD")
                {
                    command.env_remove(&name);
                }
            }
            return Ok(command);
        }
        if intent != "open_url" {
            command.arg("-a");
        }
        command.arg(target);
    }
    #[cfg(target_os = "windows")]
    {
        if intent == "focus_window" {
            command = Command::new("powershell.exe");
            command.env("DESKDIVE_FOCUS", target).args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "if (!(New-Object -ComObject WScript.Shell).AppActivate($env:DESKDIVE_FOCUS)) { exit 1 }",
            ]);
        } else if intent == "launch_app" || intent == "open_url_in_app" {
            let (app, url_arg) = if intent == "open_url_in_app" {
                let (a, u) = target.split_once('\t').unwrap();
                (a, u)
            } else {
                (target, "")
            };
            command = Command::new("powershell.exe");
            command.env("DESKDIVE_APP", app).env("DESKDIVE_ARG", url_arg).args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "$t = $env:DESKDIVE_APP.Trim(); \
                 $exts = @($env:PATHEXT -split ';' | Where-Object { $_ }); \
                 $cmd = Get-Command -Name $t -CommandType Application -ErrorAction SilentlyContinue | Where-Object { $_.Source -and (Test-Path -LiteralPath $_.Source -PathType Leaf) -and ($exts -contains [System.IO.Path]::GetExtension($_.Source)) } | Select-Object -First 1; \
                 if ($cmd) { try { if ($env:DESKDIVE_ARG) { Start-Process -FilePath $cmd.Source -ArgumentList $env:DESKDIVE_ARG -ErrorAction Stop } else { Start-Process -FilePath $cmd.Source -ErrorAction Stop }; exit 0 } catch { exit 1 } }; \
                 $exe = if ($t -match '\\.exe$') { $t } else { $t + '.exe' }; \
                 foreach ($root in @('HKCU:', 'HKLM:')) { \
                     $p = (Get-ItemProperty -LiteralPath ($root + '\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\App Paths\\' + $exe) -ErrorAction SilentlyContinue).'(default)'; \
                     if ($p) { \
                         $p = [Environment]::ExpandEnvironmentVariables($p.Trim('\"')); \
                         if (Test-Path -LiteralPath $p -PathType Leaf) { try { if ($env:DESKDIVE_ARG) { Start-Process -FilePath $p -ArgumentList $env:DESKDIVE_ARG -ErrorAction Stop } else { Start-Process -FilePath $p -ErrorAction Stop }; exit 0 } catch { exit 1 } } \
                     } \
                 }; \
                 $apps = @(Get-StartApps); \
                 $app = $apps | Where-Object { $_.AppID -ieq $t } | Select-Object -First 1; \
                 if (-not $app) { $app = $apps | Where-Object { $_.Name -ieq $t } | Select-Object -First 1 }; \
                 if (-not $app) { $app = $apps | Where-Object { $_.Name.IndexOf($t, [System.StringComparison]::OrdinalIgnoreCase) -ge 0 } | Select-Object -First 1 }; \
                 if ($app) { $arg = 'shell:AppsFolder\\' + $app.AppID; Start-Process -FilePath explorer.exe -ArgumentList ('\"' + $arg.Replace('\"', '\"\"') + '\"'); exit 0 }; \
                 exit 1",
            ]);
        } else {
            command = Command::new("explorer.exe");
            command.arg(target);
        }
        // CREATE_NO_WINDOW: prevent helper console windows from flashing.
        command.creation_flags(0x0800_0000);
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    return Err(DesktopError::Unavailable(format!("Unsupported intent: {intent}")).into());
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    {
        // Launched children (and the fixed powershell/explorer helpers) must
        // not inherit provider credentials from this process's environment.
        for (name, _) in std::env::vars_os() {
            let upper = name.to_string_lossy().to_ascii_uppercase();
            if upper.contains("API_KEY")
                || upper.contains("SECRET")
                || upper.contains("TOKEN")
                || upper.contains("PASSWORD")
            {
                command.env_remove(&name);
            }
        }
        Ok(command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn native_commands_keep_targets_in_one_argument() {
        for (intent, target, program, args) in [
            (
                "open_url",
                "https://example.org/?a=1&b=2",
                "xdg-open",
                vec!["https://example.org/?a=1&b=2"],
            ),
            (
                "launch_app",
                "org.example.Editor",
                "gtk-launch",
                vec!["org.example.Editor"],
            ),
            (
                "focus_window",
                "Draft & Notes",
                "wmctrl",
                vec!["-a", "Draft & Notes"],
            ),
        ] {
            let command = launcher(intent, target, false).unwrap();
            assert_eq!(command.as_std().get_program(), program);
            assert_eq!(command.as_std().get_args().collect::<Vec<_>>(), args);
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_launch_app_passes_target_via_env_to_powershell() {
        let chrome = launcher("launch_app", "Google Chrome", false).unwrap();
        let firefox = launcher("launch_app", "Mozilla Firefox", false).unwrap();
        let chrome_cmd = chrome.as_std();
        let firefox_cmd = firefox.as_std();
        assert_eq!(chrome_cmd.get_program(), "powershell.exe");
        assert_eq!(firefox_cmd.get_program(), "powershell.exe");
        let chrome_envs: Vec<_> = chrome_cmd.get_envs().collect();
        let firefox_envs: Vec<_> = firefox_cmd.get_envs().collect();
        assert!(chrome_envs.contains(&(
            std::ffi::OsStr::new("DESKDIVE_APP"),
            Some(std::ffi::OsStr::new("Google Chrome"))
        )));
        assert!(firefox_envs.contains(&(
            std::ffi::OsStr::new("DESKDIVE_APP"),
            Some(std::ffi::OsStr::new("Mozilla Firefox"))
        )));
        assert_eq!(
            chrome_cmd.get_args().collect::<Vec<_>>(),
            firefox_cmd.get_args().collect::<Vec<_>>()
        );

        let url = launcher("open_url", "https://example.org", false).unwrap();
        assert_eq!(url.as_std().get_program(), "explorer.exe");
    }

    #[test]
    fn owner_approved_shell_launch_passes_launcher() {
        // A local owner command is the only way through; without
        // it the same target is refused (covered below).
        assert!(launcher("launch_app", "powershell", true).is_ok());
        assert!(launcher("launch_app", "powershell", false).is_err());
    }

    #[test]
    fn invalid_targets_are_rejected_before_creating_a_native_command() {
        for (intent, target) in [
            ("open_url", "file:///tmp/document"),
            ("open_url", "text without a scheme"),
            ("launch_app", "/tmp/program"),
            ("launch_app", "powershell"),
            ("launch_app", "Windows Terminal"),
            ("launch_app", "cmd.exe"),
            ("launch_app", "-h"),
            ("launch_app", " -h"),
            ("focus_window", "  "),
            ("focus_window", "foo\nbar"),
        ] {
            assert!(matches!(
                launcher(intent, target, false),
                Err(ControlError::InvalidRequest(_))
            ));
        }
    }
}
