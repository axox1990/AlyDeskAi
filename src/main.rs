use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use alydeskai::{
    audio, bench,
    control::{self, ControlHandle},
    desktop::{self, DesktopBackend},
    gui, mcp,
    models::{
        ModelBundle,
        routing::{self, RoutingConfig},
    },
    overlay::{self, Overlay},
    relay,
};
use clap::{Parser, Subcommand};
use tracing_subscriber::{EnvFilter, Layer, layer::SubscriberExt, util::SubscriberInitExt};

mod doctor;
#[cfg(target_os = "linux")]
mod headless;
mod interactive;

type Error = Box<dyn std::error::Error + Send + Sync>;

macro_rules! examples {
    ($($command:literal),+ $(,)?) => {
        concat!("EXAMPLES", $("\n  alydeskai ", $command,)+ "\n\nDocumentation  https://github.com/axox1990/AlyDeskAi")
    };
}

#[derive(Parser)]
#[command(version, about = "Control your desktop with text or voice.",
    after_help = examples!("gui", "doctor", "run --text-only", "mcp --print-config"))]
struct Cli {
    /// Load model routes and profiles from a TOML file.
    #[arg(long, global = true, value_name = "TOML")]
    config: Option<PathBuf>,

    /// Distance in pixels from the top of the display to the HUD pill.
    /// Raise it on notched displays so the pill clears the camera housing
    /// (for example 72 on a 2x MacBook Pro). Clamped inside the display.
    #[arg(long, global = true, value_name = "PX", default_value_t = overlay::DEFAULT_TOP_OFFSET)]
    hud_top_offset: u32,

    /// Override automatic HUD scaling (0.5 to 3.0).
    #[arg(long, global = true, value_name = "FACTOR", value_parser = hud_scale)]
    hud_scale: Option<f32>,

    /// Display server to use. Normally detected automatically.
    #[cfg(target_os = "linux")]
    #[arg(long, global = true, value_name = "wayland|x11")]
    session: Option<alydeskai::session::Session>,

    /// Forget a display server choice saved at the prompt, then continue.
    #[cfg(target_os = "linux")]
    #[arg(long, global = true)]
    forget_session: bool,

    /// No subcommand (double-clicking the exe) opens the floating GUI
    /// on Windows; elsewhere it starts an interactive voice session.
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Open the floating AlyDeskAi bubble: hover/click to expand, type or
    /// speak commands, replies and confirmations appear inside it.
    /// Windows only for now; other platforms use `run` with the HUD.
    #[command(after_help = examples!("gui"))]
    Gui,
    /// Start an interactive session. Type quit or press Escape twice to stop.
    ///
    /// With no configuration file, voice uses Gemini Live when available.
    /// Typed sessions prefer DeepSeek. Set GEMINI_API_KEY or DEEPSEEK_API_KEY
    /// in your environment or ~/.config/alydeskai/env (legacy ~/.config/deskdive/env also read). The selected model
    /// receives your commands and screen captures when a display is connected.
    #[command(after_help = examples!("run", "run --text-only --prompt \"Describe the active window.\""))]
    Run {
        /// Start with this command.
        #[arg(long, value_name = "TEXT")]
        prompt: Option<String>,
        /// Disable microphone input and audio playback.
        #[arg(long)]
        text_only: bool,
        /// Hide the HUD. With no display, only conversation is available.
        /// Refused on its own: hiding the HUD also hides its Stop/Confirm
        /// while capture and input stay active, so it additionally requires
        /// --headless-i-understand-the-risk.
        #[arg(long)]
        headless: bool,
        /// Explicitly accept invisible operation: no HUD, no on-screen
        /// Stop/Confirm, while desktop capture and input remain active.
        /// Implies --headless.
        #[arg(long)]
        headless_i_understand_the_risk: bool,
    },
    /// Check the desktop, audio tools, local workers and model configuration.
    #[command(after_help = examples!("doctor", "doctor --json | jq .", "doctor --config alydeskai.example.toml"))]
    Doctor {
        /// Print one JSON report with checks and suggested fixes.
        #[arg(long)]
        json: bool,
    },
    /// Measure capture and selected models. Writes JSONL, JSON and CSV reports.
    #[command(after_help = examples!("bench --output runs/local", "bench --output runs/local --json | jq ."))]
    Bench {
        /// Directory for the benchmark reports.
        #[arg(long, value_name = "DIR")]
        output: PathBuf,
        /// Include OS-GUI-20. This moves the pointer and draws on the desktop.
        #[arg(long)]
        gui: bool,
        /// Also write the summary.json array to stdout.
        #[arg(long)]
        json: bool,
    },
    /// Serve desktop tools over line-delimited JSON-RPC on standard I/O.
    #[command(after_help = examples!("mcp --print-config", "mcp --headless --headless-i-understand-the-risk", "mcp --config alydeskai.example.toml"))]
    Mcp {
        /// Print an OpenCode stdio server configuration and exit.
        #[arg(long)]
        print_config: bool,
        /// Hide the HUD while keeping desktop tools available on a connected
        /// display. Refused on its own: it removes the on-screen Stop/Confirm
        /// while capture and input stay active, so it additionally requires
        /// --headless-i-understand-the-risk.
        #[arg(long)]
        headless: bool,
        /// Explicitly accept invisible operation: no HUD, no on-screen
        /// Stop/Confirm, while desktop capture and input remain active.
        /// Implies --headless.
        #[arg(long)]
        headless_i_understand_the_risk: bool,
    },
    /// Connect out to a relay and serve desktop tools through it.
    ///
    /// Outbound HTTPS only (plain HTTP is refused except to localhost);
    /// no listening socket is opened. On first run a pairing code is
    /// shown for the owner to approve; the device identity persists in
    /// ~/.config/alydeskai/relay.json. By default every relayed
    /// screenshot and action is confirmed by the owner on the HUD
    /// (tools/list, session_status and session_stop are not), on top of
    /// the MCP safety gate and physical-stop rules. Press Ctrl-C to stop.
    #[command(after_help = examples!("relay --url https://relay.example.com", "relay"))]
    Relay {
        /// Relay base URL (https). Required on first run; afterwards the
        /// persisted URL is reused. A different host mints a fresh device
        /// identity and requires pairing again.
        #[arg(long, value_name = "URL")]
        url: Option<String>,
        /// Name shown during pairing. Defaults to this machine's host name.
        #[arg(long, value_name = "NAME")]
        device_name: Option<String>,
        /// Do NOT confirm every relayed screenshot/action: only
        /// gate-classified destructive actions are confirmed, like a
        /// local MCP client. This lets a compromised relay or a
        /// prompt-injected remote model observe the screen and perform
        /// ungated actions (typing, labelled clicks, scrolling,
        /// annotating) silently. Only use it if you accept that risk,
        /// e.g. controlling the PC while away from it.
        #[arg(long)]
        relay_allow_ungated: bool,
        /// Hide the HUD while relayed desktop tools stay available.
        /// Refused on its own, exactly as for `mcp`: it removes the
        /// on-screen Stop/Confirm while capture and input remain active,
        /// so it additionally requires --headless-i-understand-the-risk.
        #[arg(long)]
        headless: bool,
        /// Explicitly accept invisible operation: no HUD, no on-screen
        /// Stop/Confirm, while desktop capture and input remain active.
        /// Implies --headless.
        #[arg(long)]
        headless_i_understand_the_risk: bool,
    },
    /// Register this executable's KDE desktop entry for KWin Wayland permissions.
    #[cfg(all(target_os = "linux", feature = "wayland"))]
    #[command(after_help = examples!("register", "register --overwrite"))]
    Register {
        /// Update an existing deskdive.desktop entry instead of refusing.
        #[arg(long)]
        overwrite: bool,
    },
}

fn hud_scale(value: &str) -> Result<f32, &'static str> {
    value
        .parse::<f32>()
        .ok()
        .filter(|v| (0.5..=3.0).contains(v))
        .ok_or("expected a finite HUD scale from 0.5 to 3.0")
}

/// What a bare `alydeskai` (double-click) does.
fn default_command() -> Command {
    #[cfg(target_os = "windows")]
    {
        Command::Gui
    }
    #[cfg(not(target_os = "windows"))]
    {
        Command::Run {
            prompt: None,
            text_only: false,
            headless: false,
            headless_i_understand_the_risk: false,
        }
    }
}

/// Whether invisible operation was explicitly accepted. `--headless` alone
/// is refused (SECURITY-AUDIT.md H5): it hides the HUD Stop/Confirm while
/// keeping desktop capture and input, so actions could execute invisibly.
/// `--headless-i-understand-the-risk` is the explicit opt-in and implies
/// `--headless`.
fn headless_mode(command: &Command) -> Result<bool, Error> {
    let (headless, acknowledged) = match command {
        Command::Run {
            headless,
            headless_i_understand_the_risk,
            ..
        }
        | Command::Mcp {
            headless,
            headless_i_understand_the_risk,
            ..
        }
        | Command::Relay {
            headless,
            headless_i_understand_the_risk,
            ..
        } => (*headless, *headless_i_understand_the_risk),
        _ => return Ok(false),
    };
    if headless && !acknowledged {
        return Err(concat!(
            "--headless alone is refused: it hides the HUD Stop/Confirm ",
            "while desktop capture and input remain active, so actions ",
            "could execute invisibly. If you really intend that, pass ",
            "--headless --headless-i-understand-the-risk."
        )
        .into());
    }
    Ok(headless || acknowledged)
}

const HEADLESS_WARNING: &str = concat!(
    "WARNING: headless mode (--headless-i-understand-the-risk): no HUD and ",
    "no on-screen Stop/Confirm. If a display is connected, desktop capture ",
    "and input remain active and actions can execute invisibly. ",
    "Double-Escape still stops locally; gated actions ",
    "fail closed without a local Confirm."
);

impl Cli {
    fn hud_options(&self) -> overlay::HudOptions {
        overlay::HudOptions {
            top_offset: self.hud_top_offset,
            scale: self.hud_scale,
        }
    }

    #[cfg(any(target_os = "macos", test))]
    fn needs_appkit(&self) -> bool {
        match &self.command {
            None | Some(Command::Gui) => true,
            Some(Command::Mcp { print_config, .. }) => {
                !print_config && !headless_mode(self.command.as_ref().unwrap()).unwrap_or(true)
            }
            Some(Command::Run { .. } | Command::Relay { .. }) => {
                !headless_mode(self.command.as_ref().unwrap()).unwrap_or(true)
            }
            Some(Command::Doctor { .. }) => true,
            Some(Command::Bench { gui, .. }) => *gui,
            #[cfg(all(target_os = "linux", feature = "wayland"))]
            Some(Command::Register { .. }) => false,
        }
    }

    fn routes(&self) -> Result<RoutingConfig, Error> {
        let text_only = matches!(
            self.command,
            Some(Command::Run {
                text_only: true,
                ..
            })
        );
        let mut config = match &self.config {
            Some(file) => RoutingConfig::from_file(file)?,
            None if matches!(
                self.command,
                None | Some(Command::Gui | Command::Run { .. } | Command::Doctor { .. })
            ) =>
            {
                RoutingConfig::interactive(text_only)
            }
            None => RoutingConfig::default(),
        };
        if text_only {
            config.routing.speech = "disabled".into();
        }
        Ok(config)
    }
}

async fn session(
    desktop: Arc<dyn DesktopBackend>,
    models: ModelBundle,
    headless: bool,
    sound: bool,
    hud: overlay::HudOptions,
) -> Result<ControlHandle, Error> {
    let overlay: Arc<dyn Overlay> = if headless {
        Arc::new(overlay::NoopOverlay)
    } else {
        overlay::platform_overlay_with_options(hud)?
    };
    let audio =
        if sound && (models.capabilities.speech_input || models.capabilities.brain_audio_output) {
            Some(audio::platform_audio()?)
        } else {
            None
        };
    Ok(control::start_control(Default::default(), desktop, overlay, audio, models).await?)
}

/// Whether a question may be put to the user. `deskdive mcp` never asks, even
/// on a terminal: stdin carries the protocol, so a prompt would corrupt it.
#[cfg(target_os = "linux")]
fn may_ask(command: &Command, stdin_is_terminal: bool, stderr_is_terminal: bool) -> bool {
    !matches!(command, Command::Mcp { .. }) && stdin_is_terminal && stderr_is_terminal
}

/// What to do about the session decision. Free of I/O so the policy can be tested.
#[cfg(target_os = "linux")]
#[derive(Debug, PartialEq, Eq)]
enum Plan {
    /// Connect to the desktop the decision describes.
    Connect,
    /// Carry on without a display: conversation and tool discovery only.
    NoDisplay(String),
    /// Ask the user which display server this is.
    Ask(String),
    /// Nobody can be asked, so use what the session itself declares.
    Assume(alydeskai::session::Session, String),
    Fail(String),
}

#[cfg(target_os = "linux")]
const HOW_TO_CHOOSE: &str =
    "Choose with --session wayland or --session x11, or set ALYDESKAI_SESSION.";

/// `optional_display`: the command is useful without a desktop (`mcp`,
/// `run --headless`). `explicit`: the user named the session with `--session`
/// or `ALYDESKAI_SESSION` (legacy `DESKDIVE_SESSION` also accepted), so a problem with it is theirs to hear about rather
/// than something to work around. `may_ask`: a question can safely be put.
#[cfg(target_os = "linux")]
fn plan(
    outcome: &alydeskai::session::Outcome,
    optional_display: bool,
    explicit: bool,
    may_ask: bool,
) -> Plan {
    use alydeskai::session::Outcome;
    match outcome {
        Outcome::Ready { .. } => Plan::Connect,
        Outcome::Headless if optional_display => {
            Plan::NoDisplay("No display found. Desktop actions are unavailable.".into())
        }
        Outcome::Headless => Plan::Fail(
            "No display found. Run inside a graphical session, or use \
             `alydeskai run --headless --headless-i-understand-the-risk --text-only` for conversation only."
                .into(),
        ),
        // Variables point at a display server that is not there. As without any
        // display, these commands still offer conversation and tool discovery.
        Outcome::Unreachable { reason } if optional_display => {
            Plan::NoDisplay(format!("{reason}. Desktop actions are unavailable."))
        }
        Outcome::Unreachable { reason } => Plan::Fail(reason.clone()),
        // A build that cannot drive the detected desktop is no worse off than
        // having no display. But if the user asked for exactly this, say so.
        Outcome::Unsupported { reason, .. } if optional_display && !explicit => {
            Plan::NoDisplay(format!("{reason}. Desktop actions are unavailable."))
        }
        Outcome::Unsupported { reason, .. } => Plan::Fail(reason.clone()),
        // The user's own input was wrong, for example a mistyped
        // ALYDESKAI_SESSION. Asking would paper over it.
        Outcome::NeedsChoice {
            reason,
            fallback: None,
        } => Plan::Fail(format!("{reason}. {HOW_TO_CHOOSE}")),
        Outcome::NeedsChoice { reason, .. } if may_ask => Plan::Ask(reason.clone()),
        // Where the signals merely disagree, do what DeskDive did before it
        // could tell, rather than refuse to start.
        Outcome::NeedsChoice {
            reason,
            fallback: Some(session),
        } => Plan::Assume(*session, reason.clone()),
    }
}

/// Whether native Wayland is what the decision needs, so that failing to start
/// it is the new code's doing and not the user's X11 setup.
#[cfg(target_os = "linux")]
fn needs_wayland(outcome: &alydeskai::session::Outcome) -> bool {
    use alydeskai::session::{Outcome, Session};
    match outcome {
        Outcome::Ready { control, .. } => control.backend == Session::Wayland,
        Outcome::Unsupported { session, .. } => *session == Session::Wayland,
        _ => false,
    }
}

/// Picks the display backend with as little user effort as possible: detect it,
/// else use the remembered answer, else ask, else explain how to choose.
///
/// Only the policy lives here: when a missing display is acceptable and when
/// asking is safe. The decision itself comes from `session::resolve`, which
/// `platform_desktop`, `doctor` and the overlay share, so it is made once.
#[cfg(target_os = "linux")]
fn linux_desktop(command: &Command) -> Result<Arc<dyn DesktopBackend>, Error> {
    use alydeskai::session::{self, Outcome};
    use std::io::IsTerminal;

    // These can run without a display, for conversation and tool discovery.
    let optional_display = matches!(command, Command::Mcp { .. } | Command::Relay { .. })
        || (matches!(command, Command::Run { .. }) && headless_mode(command).unwrap_or(false));
    let may_ask = may_ask(
        command,
        io::stdin().is_terminal(),
        io::stderr().is_terminal(),
    );

    let outcome = session::resolve();
    let named = matches!(
        &outcome,
        Outcome::Ready {
            how: session::How::Requested(_),
            ..
        } | Outcome::Unsupported {
            how: session::How::Requested(_),
            ..
        }
    );
    // A question or an assumption settles the session, and the decision is made
    // again with it. A session settled this way was not named by the user up
    // front, so it is not held to the strictness of `--session`.
    let (outcome, explicit, step) = match plan(&outcome, optional_display, named, may_ask) {
        Plan::Ask(reason) => {
            let answer = session::ask(&reason, &mut io::stdin().lock(), &mut io::stderr())?
                .ok_or(HOW_TO_CHOOSE)?;
            session::set_requested(answer.session);
            if answer.remember {
                let path = session::remember(answer.session)?;
                eprintln!(
                    "Saved to {}. To be asked again, run with --forget-session, \
                     for example `alydeskai run --forget-session`.",
                    path.display()
                );
            }
            let outcome = session::resolve();
            let step = plan(&outcome, optional_display, false, false);
            (outcome, false, step)
        }
        Plan::Assume(session, reason) => {
            tracing::warn!("{reason}. Using {session}. {HOW_TO_CHOOSE}");
            session::set_requested(session);
            let outcome = session::resolve();
            let step = plan(&outcome, optional_display, false, false);
            (outcome, false, step)
        }
        step => (outcome, named, step),
    };
    match step {
        Plan::NoDisplay(why) => {
            tracing::warn!("{why}");
            return Ok(Arc::new(headless::NoDisplay));
        }
        Plan::Fail(reason) => return Err(reason.into()),
        Plan::Connect => {}
        Plan::Ask(_) | Plan::Assume(..) => unreachable!("a settled session needs no question"),
    }
    if let Outcome::Ready { session, how, .. } = &outcome {
        tracing::info!("{session} session ({how})");
    }
    match desktop::platform_desktop() {
        // The same courtesy once the backend was actually tried: no capture helper, a
        // compositor that went away, or a build without Wayland.
        Err(e) if optional_display && !explicit && needs_wayland(&outcome) => {
            tracing::warn!("{e}. Desktop actions are unavailable.");
            Ok(Arc::new(headless::NoDisplay))
        }
        other => Ok(other?),
    }
}

async fn execute(mut cli: Cli) -> Result<(), Error> {
    if cli.command.is_none() {
        cli.command = Some(default_command());
    }
    if headless_mode(cli.command.as_ref().unwrap())? {
        eprintln!("{HEADLESS_WARNING}");
    }
    #[cfg(target_os = "linux")]
    {
        if cli.forget_session {
            match alydeskai::session::forget()? {
                true => eprintln!("Forgot the saved display server choice."),
                false => eprintln!("No saved display server choice to forget."),
            }
        }
        if let Some(session) = cli.session {
            alydeskai::session::set_requested(session);
        }
    }
    #[cfg(all(target_os = "linux", feature = "wayland"))]
    if let Some(Command::Register { overwrite }) = &cli.command {
        let path = alydeskai::desktop::kwin::register_current(*overwrite)?;
        println!("Registered KWin desktop entry at {}", path.display());
        return Ok(());
    }
    if let Some(Command::Doctor { json }) = cli.command {
        return doctor::run(cli.routes(), json, cli.hud_options()).await;
    }
    // One-time migration of legacy env-file keys into the OS credential
    // store (values never logged), then first-run setup when no key
    // exists anywhere yet.
    alydeskai::keys::migrate_legacy_env();
    if matches!(cli.command, Some(Command::Gui)) && alydeskai::keys::needs_first_run_setup() {
        gui::run_first_run_setup();
    }
    let config = cli.routes()?;
    let models = routing::build_models(&config)?;
    #[cfg(target_os = "linux")]
    let desktop = linux_desktop(cli.command.as_ref().unwrap())?;
    #[cfg(not(target_os = "linux"))]
    let desktop = desktop::platform_desktop()?;
    let hud = cli.hud_options();
    match cli.command.unwrap() {
        Command::Gui => {
            // Voice is on whenever the speech route is live (Gemini key
            // present); otherwise the panel itself explains what is
            // missing instead of failing silently.
            let voice_note = if models.capabilities.speech_input {
                None
            } else if config.routing.brain == "disabled" {
                Some(
                    "مفيش مفتاح نموذج، فالصوت والردود مش هيشتغلوا. حط مفتاح Gemini (صوت وكتابة) أو NVIDIA (كتابة بس) من ⚙ الإعدادات وافتح الأداة تاني."
                        .into(),
                )
            } else {
                Some(
                    "الصوت محتاج مفتاح Gemini من ⚙ الإعدادات. الكتابة شغالة عادي بالمزود الحالي."
                        .into(),
                )
            };
            let labels = config.provider_labels();
            let provider_note = Some(match labels.split_first() {
                Some((primary, [])) => primary.clone(),
                Some((primary, rest)) => {
                    format!(
                        "{primary} (وبدّل تلقائيًا لـ{} لو الحصة خلصت)",
                        rest.join(" ← ")
                    )
                }
                None => "مفيش نموذج".into(),
            });
            // The floating bubble/panel is the ONLY on-screen element:
            // no top HUD pill in GUI mode. Status and confirmations live
            // in the panel; the overlay is a no-op here.
            let control = session(desktop, models, true, true, hud).await?;
            let result = gui::run_gui(
                control.clone(),
                gui::GuiOptions {
                    voice_note,
                    provider_note,
                },
            )
            .await;
            control.stop().await?;
            result?;
        }
        Command::Run {
            prompt,
            text_only,
            headless,
            headless_i_understand_the_risk,
        } => {
            let headless = headless || headless_i_understand_the_risk;
            if config.routing.brain == "disabled" {
                eprintln!(
                    "No brain selected. Set DEEPSEEK_API_KEY or GEMINI_API_KEY, or choose a profile with --config."
                );
            }
            let control = session(desktop, models, headless, !text_only, hud).await?;
            let result = interactive::run(&control, prompt).await;
            control.stop().await?;
            result?;
        }
        Command::Bench { output, gui, json } => {
            let control = if gui {
                Some(session(desktop.clone(), models.clone(), false, false, hud).await?)
            } else {
                None
            };
            let result = bench::run_benchmarks(&output, &*desktop, &models, control.as_ref()).await;
            if let Some(control) = control {
                control.stop().await?;
            }
            result?;
            if json {
                let mut report = std::fs::File::open(output.join(bench::SUMMARY_JSON))?;
                let mut stdout = io::stdout().lock();
                io::copy(&mut report, &mut stdout)?;
                writeln!(stdout)?;
            } else {
                println!("Saved benchmark reports to {}", output.display());
            }
        }
        Command::Mcp {
            headless,
            headless_i_understand_the_risk,
            ..
        } => {
            let headless =
                headless || headless_i_understand_the_risk || !desktop.capabilities().capture;
            let control = session(desktop, models, headless, false, hud).await?;
            tracing::info!("MCP ready on standard I/O");
            let result = mcp::serve_stdio(control.clone()).await;
            control.stop().await?;
            result?;
        }
        Command::Relay {
            url,
            device_name,
            relay_allow_ungated,
            headless,
            headless_i_understand_the_risk,
        } => {
            let headless =
                headless || headless_i_understand_the_risk || !desktop.capabilities().capture;
            if headless && !relay_allow_ungated {
                eprintln!(
                    "[relay] WARNING: headless relay with confirm-all: there is                      no HUD to confirm on, so remote screenshots/actions will                      expire unconfirmed; only tools/list, session_status and                      session_stop will work. Drop --headless, or accept the                      risk with --relay-allow-ungated."
                );
            }
            let control = session(desktop, models, headless, false, hud).await?;
            let options = relay::RelayOptions {
                url,
                device_name,
                allow_ungated: relay_allow_ungated,
            };
            let result = tokio::select! {
                result = relay::run(control.clone(), options) => result.map_err(Error::from),
                _ = tokio::signal::ctrl_c() => {
                    eprintln!("[relay] stopping");
                    Ok(())
                }
            };
            control.stop().await?;
            result?;
        }
        Command::Doctor { .. } => unreachable!(),
        #[cfg(all(target_os = "linux", feature = "wayland"))]
        Command::Register { .. } => unreachable!(),
    }
    Ok(())
}

fn start(cli: Cli) -> Result<(), Error> {
    tokio::runtime::Runtime::new()?.block_on(execute(cli))
}

/// Double-clicking the exe gives it a fresh console nobody asked for.
/// When this process is the console's only client (not launched from a
/// terminal) and the GUI is what will open, detach so only the bubble
/// shows. Returns true when detached, so a startup error can still be
/// shown in a message box instead of vanishing.
#[cfg(target_os = "windows")]
fn detach_own_console(cli: &Cli) -> bool {
    use windows_sys::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
    if !matches!(cli.command, None | Some(Command::Gui)) {
        return false;
    }
    let mut pids = [0u32; 2];
    let count = unsafe { GetConsoleProcessList(pids.as_mut_ptr(), 2) };
    if count == 1 {
        unsafe { FreeConsole() != 0 }
    } else {
        false
    }
}

#[cfg(not(target_os = "windows"))]
fn detach_own_console(_cli: &Cli) -> bool {
    false
}

#[cfg(target_os = "windows")]
fn show_error_box(message: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    let text: Vec<u16> = message.encode_utf16().chain([0]).collect();
    let title: Vec<u16> = "AlyDeskAi".encode_utf16().chain([0]).collect();
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

fn dispatch(cli: Cli) -> Result<(), Error> {
    let detached = detach_own_console(&cli);
    let result = dispatch_inner(cli);
    if detached && let Err(error) = &result {
        #[cfg(target_os = "windows")]
        show_error_box(&error.to_string());
        #[cfg(not(target_os = "windows"))]
        let _ = error;
    }
    result
}

fn dispatch_inner(cli: Cli) -> Result<(), Error> {
    // Arabic/UTF-8 console output on Windows (no-op elsewhere). Encoding
    // only; legacy conhost bidi limits are documented in FORK-NOTES.md.
    relay::enable_utf8_console();
    // Refuse --headless alone before anything starts or is printed: a printed
    // config must not hand an MCP client a command that runs invisibly
    // without the explicit acknowledgement travelling with it.
    let headless = cli
        .command
        .as_ref()
        .map(headless_mode)
        .transpose()?
        .unwrap_or(false);
    // Refuse a non-HTTPS relay URL before any session/HUD starts.
    if let Some(Command::Relay { url: Some(url), .. }) = &cli.command {
        relay::validate_relay_url(url)?;
    }
    // Printing a config must not start AppKit, initialize a desktop, or read credentials.
    if matches!(
        cli.command,
        Some(Command::Mcp {
            print_config: true,
            ..
        })
    ) {
        #[cfg(target_os = "linux")]
        if cli.forget_session {
            // Printing changes nothing, so forgetting would silently not happen.
            return Err(
                "--forget-session cannot be combined with `mcp --print-config`, \
                 which only prints. Run `alydeskai run --forget-session` on its own first."
                    .into(),
            );
        }
        let mut command = vec![
            std::env::current_exe()?.canonicalize()?,
            PathBuf::from("mcp"),
        ];
        if headless {
            command.push(PathBuf::from("--headless"));
            command.push(PathBuf::from("--headless-i-understand-the-risk"));
        }
        // The MCP client starts the server later, with its own environment. A
        // session chosen here must travel with the command, or a mixed desktop
        // would quietly fall back to XWayland.
        #[cfg(target_os = "linux")]
        if let Some(session) = cli.session {
            command.extend([PathBuf::from("--session"), PathBuf::from(session.id())]);
        }
        if let Some(file) = cli.config {
            command.extend([PathBuf::from("--config"), std::path::absolute(file)?]);
        }
        if cli.hud_top_offset != overlay::DEFAULT_TOP_OFFSET {
            command.extend([
                PathBuf::from("--hud-top-offset"),
                PathBuf::from(cli.hud_top_offset.to_string()),
            ]);
        }
        if let Some(scale) = cli.hud_scale {
            command.extend([
                PathBuf::from("--hud-scale"),
                PathBuf::from(scale.to_string()),
            ]);
        }
        let config = serde_json::json!({"mcp":{"servers":{"alydeskai":{
            "type":"local", "command":serde_json::to_value(command)?
        }}}});
        let mut stdout = io::stdout().lock();
        serde_json::to_writer_pretty(&mut stdout, &config)?;
        writeln!(stdout)?;
        return Ok(());
    }
    // Keep both the JSON-RPC channel and third-party protocol payloads out of logs.
    tracing_subscriber::registry()
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")))
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_ansi(false)
                .without_time()
                .with_filter(tracing_subscriber::filter::filter_fn(|meta| {
                    meta.target().starts_with("alydeskai")
                })),
        )
        .init();
    #[cfg(target_os = "macos")]
    if cli.needs_appkit() {
        return alydeskai::overlay::run_with_appkit(move || start(cli))?;
    }
    start(cli)
}

fn main() -> ExitCode {
    // Restore any desktop state we changed (e.g. panel-stolen foreground)
    // even if a thread panics. See guardian.rs.
    alydeskai::guardian::install_panic_hook();
    match dispatch(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("AlyDeskAi: {e}");
            ExitCode::FAILURE
        }
    }
}

#[test]
fn appkit_only_starts_for_commands_that_use_the_hud() {
    let needs_appkit = |args: &[&str]| Cli::try_parse_from(args).unwrap().needs_appkit();
    assert!(needs_appkit(&["deskdive", "mcp"]));
    assert!(!needs_appkit(&["deskdive", "mcp", "--headless"]));
    assert!(!needs_appkit(&[
        "deskdive",
        "mcp",
        "--headless-i-understand-the-risk"
    ]));
    assert!(!needs_appkit(&["deskdive", "mcp", "--print-config"]));
    assert!(!needs_appkit(&["deskdive", "run", "--headless"]));
    assert!(needs_appkit(&["deskdive", "doctor"]));
    assert!(needs_appkit(&[
        "deskdive",
        "relay",
        "--url",
        "https://x.example"
    ]));
    assert!(!needs_appkit(&[
        "deskdive",
        "relay",
        "--headless-i-understand-the-risk"
    ]));
}

#[test]
fn headless_alone_is_refused_and_acknowledgement_implies_headless() {
    let mode =
        |args: &[&str]| headless_mode(Cli::try_parse_from(args).unwrap().command.as_ref().unwrap());
    for args in [
        &["deskdive", "run", "--headless"][..],
        &["deskdive", "mcp", "--headless"][..],
        &["deskdive", "mcp", "--headless", "--print-config"][..],
        &["deskdive", "relay", "--headless"][..],
    ] {
        let error = mode(args).unwrap_err().to_string();
        assert!(
            error.contains("--headless-i-understand-the-risk"),
            "{args:?}: {error}"
        );
    }
    assert!(!mode(&["deskdive", "run"]).unwrap());
    assert!(!mode(&["deskdive", "mcp"]).unwrap());
    assert!(
        mode(&[
            "deskdive",
            "run",
            "--headless",
            "--headless-i-understand-the-risk"
        ])
        .unwrap()
    );
    // The acknowledgement alone is explicit enough to imply headless.
    assert!(mode(&["deskdive", "mcp", "--headless-i-understand-the-risk"]).unwrap());
    assert!(!mode(&["deskdive", "relay"]).unwrap());
    assert!(mode(&["deskdive", "relay", "--headless-i-understand-the-risk"]).unwrap());
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use alydeskai::session::{Control, How, Outcome, Session};

    use super::*;

    #[test]
    fn mcp_never_asks_even_on_a_terminal_but_interactive_commands_do() {
        let mcp = Command::Mcp {
            print_config: false,
            headless: false,
            headless_i_understand_the_risk: false,
        };
        let run = Command::Run {
            prompt: None,
            text_only: false,
            headless: false,
            headless_i_understand_the_risk: false,
        };
        let bench = Command::Bench {
            output: PathBuf::new(),
            gui: false,
            json: false,
        };
        for (stdin, stderr) in [(true, true), (true, false), (false, true), (false, false)] {
            assert!(!may_ask(&mcp, stdin, stderr), "{stdin} {stderr}");
        }
        for command in [&run, &bench] {
            assert!(may_ask(command, true, true));
            assert!(!may_ask(command, false, true), "piped stdin cannot answer");
            assert!(
                !may_ask(command, true, false),
                "nowhere to show the question"
            );
        }
    }

    fn ready(session: Session, backend: Session, how: How) -> Outcome {
        Outcome::Ready {
            session,
            how,
            control: Control {
                backend,
                note: None,
            },
        }
    }

    fn unsupported(how: How) -> Outcome {
        Outcome::Unsupported {
            session: Session::Wayland,
            how,
            reason: "no wayland in this build".into(),
        }
    }

    fn unreachable() -> Outcome {
        Outcome::Unreachable {
            reason: "WAYLAND_DISPLAY=wayland-9 set, but nothing answers there".into(),
        }
    }

    fn disagree() -> Outcome {
        Outcome::NeedsChoice {
            reason: "they disagree".into(),
            fallback: Some(Session::X11),
        }
    }

    fn typo() -> Outcome {
        Outcome::NeedsChoice {
            reason: "ALYDESKAI_SESSION: 'mir' is not 'wayland' or 'x11'".into(),
            fallback: None,
        }
    }

    fn no_display(plan: &Plan) -> bool {
        matches!(plan, Plan::NoDisplay(_))
    }

    #[test]
    fn commands_that_work_without_a_desktop_keep_working_when_none_is_usable() {
        let detected = || How::Detected("WAYLAND_DISPLAY=wayland-1".into());
        // No display, a dead one, or a build that cannot drive the one found.
        for outcome in [
            Outcome::Headless,
            unreachable(),
            unsupported(detected()),
            unsupported(How::Remembered),
        ] {
            for may_ask in [false, true] {
                assert!(
                    no_display(&plan(&outcome, true, false, may_ask)),
                    "{outcome:?}"
                );
            }
            // Commands that need a desktop say why they cannot start.
            assert!(
                matches!(plan(&outcome, false, false, true), Plan::Fail(_)),
                "{outcome:?}"
            );
        }
    }

    #[test]
    fn naming_a_session_that_cannot_be_driven_is_an_error_even_for_mcp() {
        let named = unsupported(How::Requested("--session"));
        assert!(matches!(plan(&named, true, true, false), Plan::Fail(_)));
        // The same decision, reached by detection, is not.
        assert!(no_display(&plan(&named, true, false, false)));
    }

    #[test]
    fn a_mistyped_session_is_an_error_without_a_question_even_on_a_terminal() {
        for may_ask in [false, true] {
            for optional in [false, true] {
                let Plan::Fail(message) = plan(&typo(), optional, false, may_ask) else {
                    panic!("a typo must not be asked about");
                };
                assert!(message.contains("'mir'") && message.contains("--session"));
            }
        }
    }

    #[test]
    fn disagreeing_signals_are_asked_about_only_when_someone_can_answer() {
        assert!(matches!(
            plan(&disagree(), false, false, true),
            Plan::Ask(_)
        ));
        for optional in [false, true] {
            assert!(matches!(
                plan(&disagree(), optional, false, false),
                Plan::Assume(Session::X11, _)
            ));
        }
    }

    #[test]
    fn a_decision_that_can_be_driven_is_connected_to() {
        let wayland = ready(Session::Wayland, Session::Wayland, How::Remembered);
        for optional in [false, true] {
            assert_eq!(plan(&wayland, optional, true, false), Plan::Connect);
        }
    }

    #[test]
    fn only_native_wayland_is_forgiven_when_it_fails_to_start() {
        let detected = || How::Detected("x".into());
        assert!(needs_wayland(&ready(
            Session::Wayland,
            Session::Wayland,
            detected()
        )));
        assert!(needs_wayland(&unsupported(detected())));
        // XWayland driven as X11, plain X11 and everything else keep failing
        // loudly, as they always did.
        assert!(!needs_wayland(&ready(
            Session::Wayland,
            Session::X11,
            detected()
        )));
        assert!(!needs_wayland(&ready(
            Session::X11,
            Session::X11,
            detected()
        )));
        assert!(!needs_wayland(&Outcome::Headless));
        assert!(!needs_wayland(&unreachable()));
    }
}
