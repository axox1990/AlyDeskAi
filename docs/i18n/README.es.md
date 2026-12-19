> **AlyDeskAi fork notice:** This translated page is inherited from upstream DeskDive and may still reference upstream downloads/installers. Do NOT install from upstream links below; AlyDeskAi has no published releases yet — build from this fork with `cargo build --release --locked`. See the English README for current, security-reviewed instructions.

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../assets/deskdive-logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="../../assets/deskdive-logo-light.png">
  <img alt="DeskDive" src="../../assets/deskdive-logo-light.png" width="320">
</picture>

# DeskDive

**Alternativa libre en Rust nativo de ~17 MB a OpenAI Skydive. Clics locales en milisegundos con cualquier modelo.**

<p>
  <a href="../../README.md">English</a> |
  <a href="../../README.zh-CN.md">简体中文</a> |
  <a href="./README.ja.md">日本語</a> |
  <a href="./README.ko.md">한국어</a> |
  Español |
  <a href="./README.pt-BR.md">Português</a>
</p>

<p>
  <a href="#download">Descarga</a> ·
  <a href="#quick-start">Inicio rápido</a> ·
  <a href="#models-and-cost">Modelos y costo</a> ·
  <a href="#mcp">MCP</a> ·
  <a href="#safety">Seguridad</a> ·
  <a href="#benchmarks">Benchmarks</a> ·
  <a href="#faq">FAQ</a>
</p>

<p>
  <a href="https://github.com/lymvista/DeskDive/discussions">Discussions</a> ·
  <a href="../../CONTRIBUTING.md">Contribuir</a> ·
  <a href="../../GOVERNANCE.md">Gobernanza</a> ·
  <a href="../../SECURITY.md">Seguridad</a> ·
  <a href="https://lymvista.github.io/DeskDive/">Sitio web</a> ·
  <a href="https://lymvista.github.io/DeskDive/notes/v0-3-and-protocol/es/">Notas técnicas</a>
</p>

<p>
  <a href="https://github.com/lymvista/DeskDive/releases/tag/v0.3.0"><img alt="Release v0.3.0" src="https://img.shields.io/badge/release-v0.3.0-D94E28?style=flat-square"></a>
  <a href="../../LICENSE-MIT"><img alt="License: MIT OR Apache-2.0" src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-111214?style=flat-square"></a>
  <img alt="Rust 1.89+" src="https://img.shields.io/badge/rust-~17%20MB%20binary-111214?style=flat-square">
  <img alt="Platforms" src="https://img.shields.io/badge/platform-Linux%20|%20macOS%20|%20Windows-555555?style=flat-square">
  <a href="../../skills/deskdive/SKILL.md"><img alt="MCP stdio server" src="https://img.shields.io/badge/MCP-stdio%20server-111214?style=flat-square"></a>
</p>

<img alt="Captura real de DeskDive controlando Google Chrome y Excalidraw con exclusión del HUD en pantalla, compuerta Confirm y parada instantánea" src="../../assets/deskdive-demo.gif" width="880">

<sub>Captura en vivo sobre X11 controlando Google Chrome y Excalidraw: el HUD transparente se excluye de los fotogramas, los clics destructivos se detienen en `Confirm action?`, el Stop responde en `10.74 ms` y Cancel en `15.89 ms`.</sub>

</div>

DeskDive compila en un único binario nativo de Rust de **~17 MB** sin Electron ni Chromium incrustado. Las operaciones locales corren en milisegundos: captura 1080p en **menos de 6 ms** (`5.74 ms` p50), clics en escritorio real y parada de emergencia en **10–15 ms** (`10.74 ms`), ciclos completos de control de escritorio en **49 ms/paso (~20 acciones/s)** y control local de puntero por GPU con `Dexter-1-0.8B` en **menos de 25 ms/paso (~40 pasos/s)** sobre una RTX 4090.

Usa **cualquier modelo** (`DeepSeek`, `Gemini 4 Live`, `Ollama`, workers locales en GPU o cualquier API compatible con OpenAI), o conecta `deskdive mcp` directo a Claude Code, Codex, Cursor o OpenCode. Casos cotidianos habituales:

- Pedir por voz o texto inspeccionar una ventana abierta, resumir un error de interfaz o completar un formulario entre aplicaciones.
- Conectar un agente de código al navegador en vivo vía MCP para reproducir un bug de diseño, aplicar un arreglo y verificar el resultado en pantalla.
- Trabajar sin conexión con `Ollama` local y Whisper STT local (`openai-transcribe`) para que las capturas y el audio nunca salgan del equipo.
- Intervenir en cualquier momento moviendo el ratón o tocando una tecla para pausar, o bloquear clics destructivos tras un botón local `Confirm`.

---

<a id="download"></a>
## Descarga

### Haz que tu agente de código lo instale y conecte

Pega esto en Claude Code, Codex, Cursor u OpenCode (o instala la skill con `npx skills add lymvista/DeskDive`):

```text
Read https://raw.githubusercontent.com/lymvista/DeskDive/main/skills/deskdive/SKILL.md and set up DeskDive for me. Install the binary, run `deskdive doctor --json`, and add the `deskdive` stdio entry from `deskdive mcp --print-config` without modifying existing providers or environment variables.
```

### Instalar directamente o bajar un binario de release

```sh
# Linux o macOS
curl -fsSL https://raw.githubusercontent.com/lymvista/DeskDive/main/scripts/install.sh | sh

# Desde el código fuente (Rust 1.89+)
cargo install --locked --git https://github.com/lymvista/DeskDive
```

```powershell
# Windows (PowerShell)
irm https://raw.githubusercontent.com/lymvista/DeskDive/main/scripts/install.ps1 | iex
```

Descargas directas de la versión [`v0.3.0`](https://github.com/lymvista/DeskDive/releases/tag/v0.3.0) ([`SHA256SUMS`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/SHA256SUMS)):

| Plataforma | Descarga directa | Target triple |
| --- | --- | --- |
| Windows x64 | [`deskdive-x86_64-pc-windows-msvc.zip`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-x86_64-pc-windows-msvc.zip) | `x86_64-pc-windows-msvc` |
| macOS Apple Silicon | [`deskdive-aarch64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-aarch64-apple-darwin.tar.gz) | `aarch64-apple-darwin` |
| macOS Intel | [`deskdive-x86_64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-x86_64-apple-darwin.tar.gz) | `x86_64-apple-darwin` |
| Linux x86_64 | [`deskdive-x86_64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-x86_64-unknown-linux-gnu.tar.gz) | `x86_64-unknown-linux-gnu` |
| Linux ARM64 | [`deskdive-aarch64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-aarch64-unknown-linux-gnu.tar.gz) | `aarch64-unknown-linux-gnu` |

- **Primer uso en Windows**: Los binarios aún no cuentan con firma Authenticode. Comprueba el archivo contra `SHA256SUMS` si lo deseas y haz clic en **Más información -> Ejecutar de todas formas** si SmartScreen pregunta.
- **Configuración en macOS**: Consulta [docs/macos.md](../../docs/macos.md) para quitar la cuarentena de Gatekeeper (`xattr -d com.apple.quarantine`), conceder permisos de Grabación de pantalla y Accesibilidad, ajuste de notch y soporte `ScreenCaptureKit` en macOS 14+.
- **Linux X11 / Wayland**: Probado principalmente sobre Linux X11; los escritorios Wayland con XWayland funcionan de forma automática y los detalles de `--features wayland` están en [docs/wayland.md](../../docs/wayland.md) (los binarios Linux x86_64 de `v0.3.0` se compilan sobre Ubuntu 24.04 / `GLIBC 2.39`).

---

<a id="quick-start"></a>
## Inicio rápido

### Pruébalo primero sin ninguna clave de API

Puedes comprobar pantalla y audio, imprimir la entrada MCP local y medir la captura en tu máquina sin cuentas ni claves:

```sh
deskdive doctor --json
deskdive mcp --print-config
deskdive bench --output runs/local --json
```

### Conecta un modelo y ejecuta

1. Guarda tus claves de API fuera de git (omite este paso si usas `Ollama` local con [`alydeskai.example.toml`](../../alydeskai.example.toml)):

   ```sh
   mkdir -p ~/.config/deskdive && chmod 700 ~/.config/deskdive
   printf 'GEMINI_API_KEY=...\nDEEPSEEK_API_KEY=...\n' > ~/.config/deskdive/env
   chmod 600 ~/.config/deskdive/env
   ```

2. Inicia una sesión interactiva:

   ```sh
   # Sesión de voz + pantalla (usa Gemini 4 Live cuando GEMINI_API_KEY está definida)
   deskdive run

   # Sesión por texto sin micrófono (prefiere DeepSeek si DEEPSEEK_API_KEY está definida)
   deskdive run --text-only --prompt "Describe the active window."

   # Enrutamiento explícito en TOML (Ollama, DeepSeek fast/reason, GPU local o router)
   alydeskai run --config alydeskai.example.toml
   ```

---

<a id="models-and-cost"></a>
## Modelos y costo

El runtime predeterminado de DeskDive (`motor = "direct"`, `verify = "os"`) **no depende de CUDA** y funciona en GPUs AMD, Apple Silicon, gráficas integradas Intel y máquinas solo con CPU. Los workers opcionales de PyTorch en `engine/` son estrictamente opcionales.

| Caso de uso | Configuración recomendada | Costo frente a Skydive (`$100–$500/mes`) | Env / config requerido |
| --- | --- | --- | --- |
| **Gratis y 100% offline** | `Ollama` local + Whisper local (`openai-transcribe`) + `direct` / `os` | **$0** (corre en tu equipo; sin CUDA) | Apuntar `[profiles.*]` en [`alydeskai.example.toml`](../../alydeskai.example.toml) a `127.0.0.1` (sin clave en localhost) |
| **Uso diario económico** | `DeepSeek` (`deepseek-chat` rápido o razonamiento bajo) + `direct` / `os` | **Centavos por hora** de uso habitual (pago por uso) | `DEEPSEEK_API_KEY` |
| **Voz + pantalla en vivo** | `Gemini 4 Live` (`models/gemini-4-live`) + `passthrough` | **Cobro por minuto de API** mientras la sesión está activa | `GEMINI_API_KEY` |
| **GPU local de alta tasa** | `Dexter-1-0.8B` (`24.83 ms` puntero) + `VLX-Decide-1.0-2B` | **$0** en tarifas de API (`~3.1 GiB` / `5.7 GiB` VRAM) | [`engine/dexter`](../../engine/dexter) y [`engine/vlx`](../../engine/vlx) opcionales (`OPENAI_API_KEY` / `DESKDIVE_ROUTER_KEY` para el planificador) |

---

<a id="mcp"></a>
## Usar DeskDive desde agentes de código (MCP)

`deskdive mcp` expone observación del escritorio, acciones con compuerta y overlays mediante JSON-RPC delimitado por líneas en `stdin`/`stdout` (pasa `deskdive mcp --headless` para mantener activas las herramientas sin dibujar la barra HUD). Ejecuta `deskdive mcp --print-config` para obtener la ruta exacta del binario:

- **OpenCode**: pega el bloque `mcp.servers.deskdive` impreso por `deskdive mcp --print-config`.
- **Claude Code (`.mcp.json`) / Cursor (`.cursor/mcp.json`)**:
  ```json
  { "mcpServers": { "deskdive": { "command": "/abs/path/to/deskdive", "args": ["mcp"] } } }
  ```
- **Codex (`~/.codex/config.toml`)**:
  ```toml
  [mcp_servers.deskdive]
  command = "/abs/path/to/deskdive"
  args = ["mcp"]
  ```

| Herramienta MCP | Propósito |
| --- | --- |
| `desktop_observe` | Captura una captura PNG sin el HUD y la geometría de pantallas (`monitor_id` y `max_size` opcionales). |
| `desktop_act` | Envía una acción de puntero/tecla/espera o actualización semántica (`envelope` bloquea coordenadas obsoletas; clics destructivos paran en `Confirm`). |
| `overlay_annotate` | Dibuja resaltados transparentes al clic (`circle`, `box`, `arrow`, `label`) o limpia el lienzo con una lista vacía. |
| `session_status` | Lee el estado de control actual (`Active`, `Paused`, `Reviewing`, etc.) y contadores de revisión. |
| `session_stop` | Detiene la automatización, suelta teclas/botones presionados y limpia el audio pendiente al instante. |

---

<a id="safety"></a>
## Seguridad y qué sale de tu equipo

- **Control físico inmediato**: mover el ratón físico más allá de la zona muerta o pulsar cualquier tecla pausa la automatización al instante.
- **Interruptor de parada instantánea**: pulsar `Escape` dos veces o hacer clic en `Stop` del HUD detiene la sesión y suelta entradas activas (`10.74 ms` medidos).
- **Bloqueo local `Confirm`**: las acciones destructivas quedan congeladas en `Reviewing` hasta que hagas clic físico en `Confirm` sobre el overlay local; ninguna llamada MCP ni entrada sintética puede saltárselo.
- **Exclusión del HUD**: la capa flotante se excluye de las capturas del propio DeskDive.

| Modo | Qué sale de tu equipo | Destino | Cuándo |
| --- | --- | --- | --- |
| `deskdive doctor` / `bench` (local) | Nada | Solo máquina local (`doctor` solo sondea TCP hacia hosts configurados) | Durante comprobaciones locales |
| `Ollama` local + Whisper + `os` | Nada | Endpoint `127.0.0.1` / LAN configurado | Solo durante comandos activos |
| Nube por turnos (`DeepSeek` / OpenAI-compat) | Capturas sin HUD + instrucciones/historial | Endpoint API configurado | Una vez por turno al enviar comando |
| Audio + pantalla en vivo (`Gemini 4 Live`) | Audio PCM de micrófono + capturas periódicas | API de Google Gemini Live | De forma continua mientras la sesión viva está activa |

> [!IMPORTANT]
> Al usar **Gemini Live**, el audio del micrófono y capturas periódicas de pantalla se transmiten de forma continua mientras dure la sesión. Cierra ventanas sensibles antes de empezar y pulsa `Escape` dos veces o `Stop` para cortar captura y audio al instante. Las configuraciones con `Ollama` local + Whisper no envían fotogramas ni audio fuera del equipo.

---

<a id="works"></a>
## Cómo funciona DeskDive

![Bucle de cuatro pasos de DeskDive: captura, planificador/router, compuerta de seguridad y ejecutor local](../../assets/deskdive-how-it-works.png)

Los bucles tradicionales de capturas se quedan esperando entre clics por viajes de ida y vuelta a la nube. DeskDive mantiene el enrutamiento intercambiable en [`alydeskai.example.toml`](../../alydeskai.example.toml) mientras ejecuta en Rust local la captura, comprobación de foco de ventanas del sistema y control de seguridad.

---

<a id="compare"></a>
## DeskDive vs OpenAI Skydive

![Comparación entre DeskDive y OpenAI Skydive a diciembre de 2026](../../assets/deskdive-benchmarks.png)

*Comparación verificada a diciembre de 2026.*

| Aspecto | DeskDive | OpenAI Skydive |
| --- | --- | --- |
| **Licencia** | `MIT OR Apache-2.0` | Propietario |
| **Modelos** | **Cualquier modelo** (`DeepSeek`, `Gemini 4 Live`, `Ollama`, APIs compatibles con OpenAI, CUDA opcional `Dexter` / `VLX`) | Solo modelos de OpenAI |
| **Plataformas** | Linux (X11 probado en hardware; Wayland tras feature flag), Windows y macOS | Solo app de ChatGPT para macOS |
| **Costo y límites** | Binario único de **~17 MB**; $0 en local o trae tus propias claves API | ChatGPT Pro (`$100 a $500/mes`) o Business Premium (`$125/mes`); límite semanal; Pro personal no disponible en EEE/Reino Unido/Suiza |
| **MCP y automatización** | Servidor nativo `deskdive mcp` stdio JSON-RPC + `doctor --json` + `bench --json` | Interfaz de escritorio orientada al consumidor |
| **Controles de seguridad** | Retoma física de ratón/teclado, doble `Escape` / `Stop` (`10.74 ms`), `Confirm` local inaccesible vía MCP | Gestionado dentro de la app de ChatGPT |

---

<a id="benchmarks"></a>
## Benchmarks medidos

Medido con `deskdive bench --output runs/...` y capturas en escritorio real sobre **Intel Core i9-14900KF (24c/32t) + NVIDIA RTX 4090 (24 GiB VRAM)** con Linux X11 (`kernel 5.15.0-204-generic`, driver `615.71.09`).

| Medición | Condición | Resultado |
| --- | --- | --- |
| Tamaño del binario release (`v0.3.0` Linux x86_64) | ELF release (`deskdive-x86_64-unknown-linux-gnu`) | **17,913,624 bytes (17.1 MiB)** |
| Captura en vivo `1920x1080` (`MIT-SHM`) | Escritorio X11 real (`n = 20`) | **5.74 ms p50** / 8.71 ms p95 |
| Predicado de foco de ventana (`FocusChanged`) | Pantalla X11 activa (`n = 19`) | **2.3 us p50** (`0.0023 ms`) |
| Bucle de control aislado `os_gui_20` | Xvfb `1280x720` (`n = 20`) | **49.32 ms p50** (~20 acciones/s) / 78.09 ms p95 |
| Ack `Stop` de HUD en Chrome + Excalidraw | `1440x900`, demo en vivo 30 fps (`284` frames) | **10.74 ms** (ack `Cancel`: **15.89 ms**) |
| `SteelmanLabs/Dexter-1-0.8B` (`engine/dexter`) | RTX 4090 (`3,082 MiB` pico VRAM) | RTT en frío **40.97 ms** -> caché emparejada **24.83 ms** (**-39.4%**, ~40 pasos/s); handshake caliente **41.79 ms** |
| `omlab/VLX-Decide-1.0-2B` (`engine/vlx`) | RTX 4090 (`5,700 MiB` pico VRAM) | **403.71 ms p50** (`12/12` veredictos correctos en diálogos cerrados y UI sin cambios) |
| `deepseek-chat` (`fast` / `reason` pensamiento bajo) | Sesión API (`n = 5`) | **1,358.83 ms p50** TTFT (fast) / **1,489.22 ms p50** TTFT (`thinking=true`, `low`) |
| `models/gemini-4-live` (16 kHz entrada / 24 kHz salida) | WebSocket bidireccional | Texto: setup `1,622.71 ms`, primer audio `2,426.12 ms`; voz: setup `1,281.46 ms`, primer audio `2,983.55 ms` |

---

<a id="roadmap"></a>
## Hoja de ruta y notas de arquitectura

En la versión `v0.3.0` aterrizaron mejoras de respuesta y compatibilidad entre plataformas: desplazamiento suavizado del puntero, decodificación nativa `norm1000` para Holo, `--device` en `engine/grounder/serve.py`, exclusión del HUD por compositor en X11, overlay animado en 5 etapas con `--hud-scale`, `SpeechOnset` reescrito para micrófonos de portátiles Windows, cierre anticipado de turnos y fusión de fotogramas en Gemini Live, `ScreenCaptureKit` en macOS 14+, cadencia de escritura Unicode en Win32, `mcp --headless`, adaptador `openai-responses` y compilación Linux x86_64 fijada en Ubuntu 24.04 (`GLIBC 2.39`).

En las siguientes iteraciones probaremos reducir la ida y vuelta de capturas por HTTP en turnos (deltas ROI en la zona del clic, acotación al monitor activo, sesiones persistentes compatibles con caché KV en motores locales y envío de estado ligero del SO junto a los píxeles), conservar la seguridad física y de `Confirm` quitando fricción con ritmo de intervención configurable, y seguir avanzando en Wayland, macOS y Windows con la comunidad. Lee las [notas técnicas completas (Español)](https://lymvista.github.io/DeskDive/notes/v0-3-and-protocol/es/) y súmate en [GitHub Discussions](https://github.com/lymvista/DeskDive/discussions).

---

<a id="faq"></a>
## FAQ

**¿DeskDive requiere una GPU NVIDIA o CUDA?**
No. La ejecución por defecto (`motor = "direct"`) y la verificación (`verify = "os"`) funcionan sin CUDA en GPUs AMD, Apple Silicon o máquinas solo con CPU usando DeepSeek, Gemini u Ollama. CUDA (`--device cuda:0`) solo aplica si arrancas los workers opcionales en Python dentro de `engine/dexter` o `engine/vlx`.

**¿Requiere macOS o una suscripción ChatGPT Pro?**
No. DeskDive publica binarios independientes para Linux, Windows y macOS y funciona con modelos locales o cualquier clave API configurada en `~/.config/deskdive/env` o en TOML.

**¿Dónde están las guías de plataforma y documentos de contribución?**
- Guías de plataforma: [Guía de macOS](../../docs/macos.md) · [Guía de Linux Wayland y X11](../../docs/wayland.md) · [Sitio web](https://lymvista.github.io/DeskDive/) · [Índice para IA `llms.txt`](../../llms.txt)
- Comunidad y gobernanza: [GitHub Discussions](https://github.com/lymvista/DeskDive/discussions) · [CONTRIBUTING.md](../../CONTRIBUTING.md) · [GOVERNANCE.md](../../GOVERNANCE.md) · [SECURITY.md](../../SECURITY.md)
- Créditos y licencia: [NOTICE](../../NOTICE) · [THIRD_PARTY_LICENSES/](../../THIRD_PARTY_LICENSES) · [`MIT`](../../LICENSE-MIT) OR [`Apache-2.0`](../../LICENSE-APACHE)
