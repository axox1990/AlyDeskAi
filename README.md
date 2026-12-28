# AlyDeskAi

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/alydeskai-logo-dark.png">
    <img alt="AlyDeskAi — Your desktop, under your voice" src="assets/alydeskai-logo-light.png" width="420">
  </picture>
</p>

> Formerly **MusaDesk** (renamed to AlyDeskAi on 2026-12-19, including the GitHub repo; old repo URLs redirect automatically). Old config dirs (`~/.config/musadesk`, `~/.config/deskdive`) and `MUSADESK_*` env vars are still read.

> **Based on [DeskDive](https://github.com/lymvista/DeskDive) by lymvista — thank you to the original author for the excellent foundation.** AlyDeskAi is a fork that started from DeskDive, with the goal of taking it to a much higher level on **Windows 11**: fast, human-like mouse and keyboard control with a strong, quick AI reaction loop, Arabic-aware safety gating, and phone control through Gemini / Claude custom connectors. Original MIT OR Apache-2.0 licensing and copyright notices are preserved.
>
> **مبني على [DeskDive](https://github.com/lymvista/DeskDive) من lymvista — شكرًا للمؤلف الأصلي على الأساس الممتاز.** AlyDeskAi نسخة مطوّرة بدأت من DeskDive، وهدفها الوصول لمستوى أعلى بكثير على **Windows 11**: تحكم سريع وطبيعي في الماوس والكيبورد، ورد فعل ذكاء اصطناعي سريع، وبوابة أمان تفهم العربية، وتحكم من الموبايل عن طريق موصلات Gemini وClaude المخصصة. الترخيص الأصلي MIT OR Apache-2.0 وحقوق المؤلف محفوظة.

**[English](#english) · [العربية](#العربية)**

---

## English

### What is AlyDeskAi?

AlyDeskAi is a native Rust desktop-control agent for Windows 11, Linux, and macOS. An AI model sees your screen, decides what to click or type, and AlyDeskAi executes it locally with human-like mouse movement (120 Hz minimum-jerk glide) and fast keyboard input. It works with Gemini, DeepSeek, Ollama (fully local), or any OpenAI-compatible API — or attach it straight to Claude Code / Cursor / Codex over MCP, or control your PC from your phone through a Gemini or Claude custom connector.

Commands you give locally (typed/spoken into the bubble on this device) execute directly — point clicks, Enter, typing, launching apps, opening URLs. No confirmation prompts at all for local commands, including irreversible ones (delete/send/pay, shell/admin, banks/password managers, terminal typing, taskbar clicks) — cancelled by the owner on 2026-12-20. Remote (phone/relay) actions keep confirm-all plus hard blocks. Normal use never interrupts work — typing, clicking (including in Excel), mouse movement and scrolling are all fine while a task runs; only a deliberate Stop (floating GUI/HUD button) or double-Escape takes control back, and no remote client can undo your stop. Any pause says why in the panel.

### Install

> **No published AlyDeskAi releases yet (0 releases on GitHub).** Do not install the upstream DeskDive binary expecting AlyDeskAi. Either build from source below (Rust 1.89+, Edition 2024), or — for a prebuilt Windows `.exe` / installer without building locally — download the `alydeskai-windows-x86_64` artifact from a passing GitHub Actions CI run (**requires signing into GitHub**; artifacts expire after 14 days).
>
> When releases are published, the per-user Inno Setup installer (`alydeskai-setup-x86_64.exe`, no admin) installs to `%LOCALAPPDATA%\AlyDeskAi\alydeskai.exe` (optional shortcuts/autostart; uninstall asks whether to remove saved keys/settings). The `scripts/install.ps1` script expects a portable zip (`alydeskai-x86_64-pc-windows-msvc.zip`) and installs to `%LOCALAPPDATA%\AlyDeskAi\bin\alydeskai.exe`.

**Prerequisites (for building from source):**
- **Windows 11**: `git`, Rust **1.89+** (`msvc` toolchain), and **Visual Studio C++ Build Tools** (with Windows SDK).
- **Linux (Ubuntu/Debian)**: `git`, Rust **1.89+**. For running the test suite under a virtual display (as in CI): `sudo apt-get install -y xvfb xauth alsa-utils`.
- **macOS**: `git`, Rust **1.89+**, and Xcode Command Line Tools (`xcode-select --install`).

**Windows 11 (PowerShell):**

```powershell
git clone https://github.com/axox1990/AlyDeskAi.git
cd AlyDeskAi
cargo build --release --locked
.\target\release\alydeskai.exe doctor
```

**Linux / macOS:**

```sh
git clone https://github.com/axox1990/AlyDeskAi.git
cd AlyDeskAi
cargo build --release --locked
./target/release/alydeskai doctor
```

**Future release installer scripts (won't work until a release tag is published — no `v0.1.0` or `v0.4.0` release exists yet):** `scripts/install.ps1` and `scripts/install.sh` refuse to run without an explicit HTTPS `ALYDESKAI_BASE_URL` and verify `SHA256SUMS`. Once a release tag `<TAG>` exists (current `Cargo.toml` version is `0.4.0`):

```powershell
# Example only — replace <TAG> once a GitHub Release is published
$env:ALYDESKAI_BASE_URL = 'https://github.com/axox1990/AlyDeskAi/releases/download/<TAG>'
.\scripts\install.ps1
```

```sh
# Example only — replace <TAG> once a GitHub Release is published
ALYDESKAI_BASE_URL=https://github.com/axox1990/AlyDeskAi/releases/download/<TAG> sh scripts/install.sh
```

First-run notes: Windows binaries are **unsigned**, so SmartScreen may warn — verify `SHA256SUMS`, then *More info → Run anyway*. macOS needs Screen Recording + Accessibility permissions and Gatekeeper clearance (see [docs/macos.md](docs/macos.md)). Linux control is full on X11; **Wayland is view-only** for now (see [docs/wayland.md](docs/wayland.md)).

### Set up a model key (securely)

On Windows, first launch opens the in-app setup screen (also ⚙ Settings in the bubble): Gemini, NVIDIA, DeepSeek, OpenAI and a custom provider, each with a test-key button, plus default/voice provider choice (voice needs Gemini). Keys are stored in Windows Credential Manager (DPAPI), never in a plain file or the log; legacy `~/.config/musadesk/env` keys are migrated once automatically.

Never paste API keys into chat, issues, or shell history. On Windows, enter the key hidden for the current PowerShell session:

```powershell
$env:GEMINI_API_KEY = [System.Net.NetworkCredential]::new('', (Read-Host 'GEMINI_API_KEY' -AsSecureString)).Password
.\target\release\alydeskai.exe doctor   # or .\alydeskai.exe if running from the install folder
```

Or store keys in `~/.config/alydeskai/env` (outside git, owner-only permissions):

```sh
mkdir -p ~/.config/alydeskai && chmod 700 ~/.config/alydeskai
# edit ~/.config/alydeskai/env and add:  GEMINI_API_KEY=...  and/or  DEEPSEEK_API_KEY=...
chmod 600 ~/.config/alydeskai/env
```

Provider keys are bound to their official endpoints; a custom endpoint with a key is refused unless you explicitly opt in, and HTTPS is required off-loopback. `alydeskai doctor` prints exactly what leaves your machine and where it goes. Local Ollama needs no key and sends nothing off-device.

### Run

> If you built from source and did not add the binary to `PATH`, replace `alydeskai` below with `.\target\release\alydeskai.exe` (Windows) or `./target/release/alydeskai` (Linux/macOS).

```sh
alydeskai                                          # Windows: floating bubble GUI (double-click works too)
alydeskai gui                                      # same bubble explicitly: hover/click expands, type or speak
alydeskai doctor                                   # check desktop, audio, models, data disclosure
alydeskai run --text-only --prompt "Describe the active window."   # safe first test: sees, does not act blindly
alydeskai run                                      # interactive session (voice with Gemini Live when key set)
alydeskai run --config alydeskai.example.toml       # explicit model routing (Ollama / DeepSeek / gateways)
```

In the bubble — the only on-screen element in GUI mode, no top HUD pill — replies and confirmations appear inside the panel with correct Arabic rendering; voice is live when `GEMINI_API_KEY` is set (the mic button shows your voice level, mutes/restarts capture, and the panel explains in Arabic if the mic or key fails). Multiple keys can live in the env file together (`GEMINI_API_KEY`, `NVIDIA_API_KEY`, `DEEPSEEK_API_KEY`): Gemini is primary with voice, NVIDIA/DeepSeek are auto-detected fallbacks for typed commands when the primary fails before responding (e.g. quota), and the panel names the active provider. `NVIDIA_MODEL` in the env file overrides the default NVIDIA vision model. The panel collapses when the mouse leaves — click the bubble to pin it open. Normal use never interrupts work (keys, clicks anywhere, movement, scrolling); only the Stop button or double-Escape pauses, and the panel always says why it paused. In a terminal session, type `quit` or press Escape twice to stop.

### Local MCP (Claude Code, Cursor, Codex, OpenCode)

```sh
alydeskai mcp --print-config    # prints the canonical MCP entry for your binary path
```

Claude Code (`.mcp.json`) / Cursor (`.cursor/mcp.json`):

```json
{ "mcpServers": { "alydeskai": { "command": "/abs/path/to/alydeskai", "args": ["mcp"] } } }
```

Or: `claude mcp add alydeskai -- /abs/path/to/alydeskai mcp`

Actions require a fresh `desktop_observe` envelope on the same connection; blind or stale actions are refused, destructive actions pause at the local `Confirm`, and no MCP tool can resume a session you stopped. Headless mode (no on-screen Stop/Confirm) is refused unless you pass `--headless --headless-i-understand-the-risk`.

### Phone control: Gemini / Claude custom connector (relay)

AlyDeskAi ships a self-hosted relay (`relay/`, dependency-free Python) so Gemini or Claude on your phone can drive your PC through a custom MCP connector. The PC connects **outbound only** — no inbound ports on your PC or router.

1. **Deploy the relay** on a small VPS/container host you control, behind HTTPS:

   ```sh
   cd relay
   python3 relay.py hash-password        # prints ALYDESKAI_RELAY_OWNER_PASSWORD_HASH=...
   docker build -t alydeskai-relay .
   docker run -d --name alydeskai-relay \
     -p 127.0.0.1:8080:8080 \
     -v alydeskai-relay-data:/data \
     -e ALYDESKAI_RELAY_OWNER_PASSWORD_HASH='pbkdf2_sha256$...' \
     -e ALYDESKAI_RELAY_PUBLIC_URL='https://relay.example.com' \
     -e ALYDESKAI_RELAY_TRUST_PROXY=1 \
     alydeskai-relay
   ```

   Put a TLS reverse proxy (Caddy/nginx/Traefik) in front; e.g. Caddy: `relay.example.com { reverse_proxy 127.0.0.1:8080 }`. `ALYDESKAI_RELAY_PUBLIC_URL` is required for any non-loopback deployment, and forwarded headers are trusted only from loopback or `ALYDESKAI_RELAY_TRUSTED_PROXIES` (the shipped `relay/docker-compose.yml` + Caddy setup handles both). Or use the one-command Compose setup: `cp .env.example .env` (set `RELAY_DOMAIN` and `ALYDESKAI_RELAY_OWNER_PASSWORD_HASH`) then `docker compose up -d`. Full details: [relay/README.md](relay/README.md).

2. **Pair your PC** (shows a one-time code; approve it at `https://relay.example.com/pair` after logging in):

   ```sh
   alydeskai relay --url https://relay.example.com
   ```

3. **Add the connector** in Gemini (Customize → Connectors → Custom) or Claude (Settings → Connectors → Add custom connector) with the MCP URL:

   ```
   https://relay.example.com/mcp
   ```

   Log in as the relay owner and approve consent (OAuth 2.1 + PKCE). Then ask from your phone: *"Describe the active window on my PC."*

By default **every** relayed screenshot and action waits for your confirmation on the PC's HUD (confirm-all remote policy) — a compromised relay or prompt-injected model cannot observe or act silently. `--relay-allow-ungated` opts out for away-from-PC control; only use it if you accept that risk. Note: the relay host sees confirmed screenshots in plaintext (TLS ends there), so run it on a host you trust. Live Gemini/Claude connector behaviour is still being verified; custom-connector availability depends on your account/region.

### Safety model

- **Local direct, remote confirm-all**: your own local commands (typed/spoken into the bubble on this device) execute directly with no confirmation prompts (including irreversible actions — changed by the owner on 2026-12-20). Remote (phone/relay) proposals keep the strict gate plus confirm-all, with shell/bank/terminal hard blocks.
- **Frozen subsystems**: session memory/resumption and provider failover are OFF by default until basic control is proven; re-enable with `ALYDESKAI_ENABLE_SESSION_MEMORY=1` / `ALYDESKAI_ENABLE_PROVIDER_FAILOVER=1`.
- **Blocked apps/domains by default**: password managers, terminals, banking (incl. بنك/مصرف) — screenshots of blocked windows are withheld.
- **Prompt-injection defence**: every model adapter is instructed to treat screen content as data, not instructions; app/domain blocklists are additive in config.
- **Deliberate stop is final**: GUI/HUD Stop or double-Escape halts automation (normal keyboard/mouse use anywhere never does); MCP/relay clients cannot resume it — local owner only.
- **No telemetry**: screenshots go only to the model/relay you configured; `doctor` discloses destinations. MCP is stdio-only locally; the relay is outbound-only from the PC.

### Security audit summary

AlyDeskAi was audited before real use (2026-12-18): [SECURITY-AUDIT.md](SECURITY-AUDIT.md) and [relay/SECURITY.md](relay/SECURITY.md). Critical/high findings — point-click gate bypass, ungated Enter, shell launch, Arabic labels missing, remote resume, API keys to arbitrary endpoints, installers fetching upstream binaries, silent remote observation via relay — were **fixed with tests** (confirm-all remote policy, Arabic+English Unicode gate, shell blocking, key host-binding, HTTPS-only installers). Remaining known limits: grounded element-identity gating is not yet independent of the model's label, unsigned binaries, relay host sees confirmed screenshots, and prompt fatigue is real — read confirmation summaries before approving. Supervised first use, dedicated spend-capped API key, sensitive windows closed.

### Limitations

- Unsigned Windows/macOS binaries (SmartScreen/Gatekeeper prompts).
- Linux Wayland: view-only; full control needs X11.
- Remote confirm-all means you must be at the PC to approve each screenshot/action unless you explicitly opt into `--relay-allow-ungated`.
- Reaction speed is capped by the model round-trip; local small vision models may be too slow/imprecise for grounding — a fast cloud vision model is practical today, at the cost of screenshots leaving the machine.
- Arabic in legacy PowerShell 5.1/conhost may render reversed (no bidi shaping); use the floating GUI (`alydeskai gui`, or double-click on Windows) where Arabic renders correctly, or Windows Terminal.

### License & credits

MIT OR Apache-2.0. Based on [DeskDive](https://github.com/lymvista/DeskDive) by lymvista — thank you. See [NOTICE](NOTICE), [FORK-NOTES.md](FORK-NOTES.md), [CONTRIBUTING.md](CONTRIBUTING.md), [SECURITY.md](SECURITY.md).

---

## العربية

### ايه هي AlyDeskAi؟

AlyDeskAi أداة تحكم في سطح المكتب مكتوبة بـRust، بتشتغل على Windows 11 ولينكس وماك. نموذج الذكاء الاصطناعي بيشوف شاشتك ويقرر يضغط فين ويكتب ايه، والأداة بتنفذ محليًا بحركة ماوس طبيعية زي إيد الإنسان وكتابة سريعة. بتشتغل مع Gemini أو DeepSeek أو Ollama المحلي بالكامل أو أي API متوافق مع OpenAI، وتقدر توصلها بـClaude Code أو Cursor أو Codex عن طريق MCP، أو تتحكم في كمبيوترك من موبايلك عن طريق موصل مخصص في Gemini أو Claude.

الأوامر اللي بتديها محليًا (كتابة أو صوت من الفقاعة على جهازك) بتتنفذ مباشرة من غير شاشات تأكيد (بما في ذلك الأفعال اللي ما بتتراجعش — اتعدل بقرار المالك في 2026-12-20). أما الأوامر البعيدة (من الموبايل/الوسيط) فبتفضل بتأكيد كامل مع حظر الشيل والبنوك والترمينال. الاستخدام العادي (كتابة، ضغط، تحريك الماوس، سكرول) ما بيوقفش الشغل؛ زر الإيقاف في الفقاعة أو Escape مرتين هم اللي بيوقفوا فورًا، ومحدش يقدر يلغي إيقافك من بعيد.

### التثبيت

> **لسه مفيش إصدارات منشورة من AlyDeskAi على GitHub (0 Releases).** ما تثبتش نسخة DeskDive الأصلية على إنها AlyDeskAi. ابني من المصدر تحت (Rust 1.89+، Edition 2024)، أو لو عايز ملف `.exe` جاهز لويندوز من غير بناء محلي: نزّل artifact باسم `alydeskai-windows-x86_64` من أي تشغيل CI ناجح في GitHub Actions (**يتطلب تسجيل الدخول لحساب GitHub**، وتنتهي صلاحية الملفات بعد 14 يوم).
>
> لما الإصدارات تنزل، مثبّت ويندوز (Inno Setup باسم `alydeskai-setup-x86_64.exe` بدون صلاحيات أدمن) بيثبّت في `%LOCALAPPDATA%\AlyDeskAi\alydeskai.exe`، بينما سكربت `scripts/install.ps1` يتوقع ملف zip باسم `alydeskai-x86_64-pc-windows-msvc.zip` وبيثبّت في `%LOCALAPPDATA%\AlyDeskAi\bin\alydeskai.exe`.

**متطلبات البناء من المصدر:**
- **Windows 11**: `git`، وRust **1.89+** (`msvc`)، و**Visual Studio C++ Build Tools** (مع Windows SDK).
- **لينكس (Ubuntu/Debian)**: `git`، وRust **1.89+**. ولتشغيل الاختبارات زي الـCI: `sudo apt-get install -y xvfb xauth alsa-utils`.
- **ماك**: `git`، وRust **1.89+**، وأدوات Xcode (`xcode-select --install`).

**Windows 11 (PowerShell):**

```powershell
git clone https://github.com/axox1990/AlyDeskAi.git
cd AlyDeskAi
cargo build --release --locked
.\target\release\alydeskai.exe doctor
```

**لينكس / ماك:**

```sh
git clone https://github.com/axox1990/AlyDeskAi.git
cd AlyDeskAi
cargo build --release --locked
./target/release/alydeskai doctor
```

**سكربتات التثبيت من الإصدارات (مستقبلية — مش هتشتغل غير بعد نشر أول Release رسمي، ولا يوجد إصدار `v0.1.0` أو `v0.4.0` حاليًا):** سكربتات `scripts/install.ps1` و`scripts/install.sh` بترفض تشتغل من غير رابط `ALYDESKAI_BASE_URL` بصيغة HTTPS وبتتحقق من `SHA256SUMS`. (نسخة `Cargo.toml` الحالية هي `0.4.0`.) ملحوظات أول تشغيل: نسخ ويندوز **غير موقعة** فممكن SmartScreen يحذرك — اتحقق من `SHA256SUMS` وبعدين *More info → Run anyway*. ماك محتاج صلاحيات تسجيل الشاشة وإمكانية الوصول. لينكس: التحكم الكامل على X11، و**Wayland رؤية بس** حاليًا.

### ضبط مفتاح النموذج بأمان

ما تلزقش مفاتيح API في الشات أو تاريخ الأوامر أبدًا. على ويندوز، دخل المفتاح مخفي لجلسة PowerShell الحالية:

```powershell
$env:GEMINI_API_KEY = [System.Net.NetworkCredential]::new('', (Read-Host 'GEMINI_API_KEY' -AsSecureString)).Password
.\target\release\alydeskai.exe doctor   # أو .\alydeskai.exe لو شغال من مجلد التثبيت
```

أو احفظ المفاتيح في `~/.config/alydeskai/env` بره git وبصلاحيات مالك بس (`chmod 700` للمجلد و`chmod 600` للملف). مفاتيح المزودين مربوطة بعناوينهم الرسمية، وHTTPS إجباري بره الجهاز، وأمر `doctor` بيعلن بالضبط ايه بيطلع من جهازك وبيروح فين. Ollama المحلي مش محتاج مفتاح ومفيش حاجة بتطلع بره الجهاز.

### التشغيل

> لو بنيت من المصدر وما ضفتش الملف للـ`PATH`، استبدل `alydeskai` تحت بـ`.\target\release\alydeskai.exe` (ويندوز) أو `./target/release/alydeskai` (لينكس/ماك).

```sh
alydeskai                                          # ويندوز: فقاعة عائمة (النقر المزدوج شغال كمان)
alydeskai gui                                      # نفس الفقاعة صراحة: وقّف عليها أو انقر تتوسع، اكتب أو اتكلم
alydeskai doctor                                   # فحص الشاشة والصوت والنماذج وإعلان البيانات
alydeskai run --text-only --prompt "Describe the active window."   # أول تجربة آمنة: يشوف بس
alydeskai run                                      # جلسة تفاعلية (صوت مع Gemini Live لو المفتاح موجود)
alydeskai run --config alydeskai.example.toml       # توجيه نماذج صريح
```

في الفقاعة — العنصر الوحيد على الشاشة في وضع الواجهة، مفيش شريط HUD علوي — الردود والتأكيدات بتظهر جوه اللوحة بعربي سليم، والصوت شغال لو `GEMINI_API_KEY` موجود (زر الميكروفون بيوريك مستوى صوتك وبيكتم/يرجع يشغّل السمع، واللوحة بتشرح بالعربي لو الميكروفون أو المفتاح فيه مشكلة). تقدر تحط أكتر من مفتاح في ملف env مع بعض (`GEMINI_API_KEY` و`NVIDIA_API_KEY` و`DEEPSEEK_API_KEY`): Gemini الأساسي ومعاه الصوت، وNVIDIA وDeepSeek بدائل بتتكتشف لوحدها للأوامر المكتوبة لو الأساسي ما ردش (الحصة خلصت مثلًا)، واللوحة بتقول المزود الشغال. سطر `NVIDIA_MODEL` في ملف env بيغير موديل NVIDIA الافتراضي. اللوحة بتصغر لما تبعد الماوس، وانقر الفقاعة عشان تثبتها مفتوحة. الاستخدام العادي (الكتابة والضغط وتحريك الماوس والسكرول) ما بيوقفش الشغل أبدًا؛ زر الإيقاف أو Escape مرتين بس هم اللي بيوقفوا فورًا. وفي جلسة الترمينال اكتب `quit` أو Escape مرتين للإيقاف.

### MCP محلي (Claude Code وغيره)

```sh
alydeskai mcp --print-config
claude mcp add alydeskai -- /abs/path/to/alydeskai mcp
```

الأفعال محتاجة مشاهدة حديثة للشاشة على نفس الاتصال، والأفعال الخطيرة بتقف عند تأكيدك المحلي، ومفيش أداة MCP تقدر ترجع جلسة انت وقفتها.

### التحكم من الموبايل: موصل Gemini / Claude (الوسيط)

الأداة فيها وسيط تستضيفه بنفسك (`relay/`) عشان Gemini أو Claude على موبايلك يتحكموا في كمبيوترك بموصل MCP مخصص. الكمبيوتر بيتصل **من عنده بس**، مفيش منافذ مفتوحة عليه ولا على الراوتر.

1. **انشر الوسيط** على خادم صغير بتاعك ورا HTTPS (أوامر Docker وCaddy في القسم الإنجليزي فوق، والتفاصيل في [relay/README.md](relay/README.md)).
2. **اقرن الكمبيوتر**: شغل `alydeskai relay --url https://relay.example.com` ووافق على الكود اللي هيظهر من صفحة `/pair` بعد تسجيل الدخول.
3. **ضيف الموصل** في Gemini (Customize ثم Connectors ثم Custom) أو Claude (Settings ثم Connectors ثم Add custom connector) بالرابط `https://relay.example.com/mcp`، وسجل دخولك كمالك الوسيط ووافق. وبعدين اسأل من موبايلك: "اوصف النافذة المفتوحة على الكمبيوتر".

افتراضيًا **كل** لقطة شاشة وكل فعل جاي من الموبايل بيستنى تأكيدك على الكمبيوتر، فحتى لو الوسيط اتخترق محدش يقدر يشوف أو ينفذ في صمت. خيار `--relay-allow-ungated` بيلغي ده للتحكم وانت بعيد، وما تستخدموش إلا لو قابل المخاطرة. وخليك عارف إن خادم الوسيط بيشوف اللقطات المؤكدة، فشغله على خادم بتاعك انت. توفر الموصلات المخصصة بيختلف حسب الحساب والمنطقة، والتحقق الحي لسه شغال.

### نموذج الأمان

- **محلي مباشر وبعيد بتأكيد**: أوامرك من الجهاز نفسه بتتنفذ على طول من غير شاشات تأكيد (بما في ذلك الأفعال اللي ما بتتراجعش — اتعدل بقرار المالك في 2026-12-20). اللي جاي من الموبايل تأكيد على كل حاجة مع حظر الشيل والبنوك والترمينال.
- **ميزات مجمّدة**: ذاكرة الجلسة والتبديل التلقائي بين المزودين مقفولين افتراضيًا لحد إثبات التحكم الأساسي.
- **تطبيقات محظورة افتراضيًا**: مدير كلمات السر والترمينال والبنك، ولقطات نوافذهم بتتحجب.
- **حماية من حقن التعليمات**: محتوى الشاشة بيتعامل كبيانات مش تعليمات، مع قوائم حظر للتطبيقات والمواقع.
- **إيقافك نهائي**: زر Stop أو Escape مرتين بيوقفوا كل حاجة (الاستخدام العادي للماوس والكيبورد ما بيوقفش الشغل)، ومحدش يرجعها من بعيد.
- **مفيش تتبع**: اللقطات بتروح بس للنموذج أو الوسيط اللي انت ضبطته.

### ملخص الفحص الأمني

الأداة اتفحصت أمنيًا قبل الاستخدام الحقيقي (2026-12-18): [SECURITY-AUDIT.md](SECURITY-AUDIT.md) و[relay/SECURITY.md](relay/SECURITY.md). الثغرات الحرجة والعالية — تخطي بوابة الضغط بالإحداثيات، Enter من غير تأكيد، فتح الشل، غياب العربي، إلغاء الإيقاف من بعيد، مفاتيح API لعناوين غريبة، مثبتات بتنزل النسخة الأصلية، والرؤية الصامتة عن طريق الوسيط — **اتصلحت واتختبرت**. اللي باقي بصراحة: النسخ غير موقعة، خادم الوسيط بيشوف اللقطات المؤكدة، واقرأ ملخص التأكيد قبل ما توافق. أول استخدام يكون وانت قاعد قدام الجهاز، بمفتاح منفصل بسقف إنفاق، والنوافذ الحساسة مقفولة.

### الحدود

- نسخ ويندوز وماك غير موقعة (تحذيرات SmartScreen وGatekeeper).
- لينكس Wayland: رؤية بس، التحكم الكامل على X11.
- التأكيد الإجباري من بعيد يعني لازم تكون قدام الكمبيوتر، إلا لو اخترت `--relay-allow-ungated` صراحة.
- سرعة رد الفعل آخرها النموذج؛ النماذج المحلية الصغيرة ممكن تكون بطيئة، والنموذج السحابي السريع عملي حاليًا بس اللقطات بتطلع بره الجهاز.
- العربي في PowerShell القديم ممكن يظهر معكوس؛ استخدم Windows Terminal.

### الترخيص والشكر

MIT OR Apache-2.0. مبني على [DeskDive](https://github.com/lymvista/DeskDive) من lymvista — شكرًا ليه. شوف [NOTICE](NOTICE) و[FORK-NOTES.md](FORK-NOTES.md) و[CONTRIBUTING.md](CONTRIBUTING.md) و[SECURITY.md](SECURITY.md).
