> **AlyDeskAi fork notice:** This translated page is inherited from upstream DeskDive and may still reference upstream downloads/installers. Do NOT install from upstream links below; AlyDeskAi has no published releases yet — build from this fork with `cargo build --release --locked`. See the English README for current, security-reviewed instructions.

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../assets/deskdive-logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="../../assets/deskdive-logo-light.png">
  <img alt="DeskDive" src="../../assets/deskdive-logo-light.png" width="320">
</picture>

# DeskDive

**OpenAI Skydive를 대체하는 ~17 MB 네이티브 Rust 오픈소스 데스크톱 제어 런타임. 어떤 모델과도 밀리초 단위로 동작합니다.**

<p>
  <a href="../../README.md">English</a> |
  <a href="../../README.zh-CN.md">简体中文</a> |
  <a href="./README.ja.md">日本語</a> |
  한국어 |
  <a href="./README.es.md">Español</a> |
  <a href="./README.pt-BR.md">Português</a>
</p>

<p>
  <a href="#download">다운로드</a> ·
  <a href="#quick-start">빠른 시작</a> ·
  <a href="#models-and-cost">모델과 비용</a> ·
  <a href="#mcp">MCP 연동</a> ·
  <a href="#safety">안전 제어와 전송 범위</a> ·
  <a href="#benchmarks">실측 벤치마크</a> ·
  <a href="#faq">FAQ</a>
</p>

<p>
  <a href="https://github.com/lymvista/DeskDive/discussions">Discussions</a> ·
  <a href="../../CONTRIBUTING.md">기여 안내</a> ·
  <a href="../../GOVERNANCE.md">거버넌스</a> ·
  <a href="../../SECURITY.md">보안</a> ·
  <a href="https://lymvista.github.io/DeskDive/">웹사이트</a> ·
  <a href="https://lymvista.github.io/DeskDive/notes/v0-3-and-protocol/ko/">설계 노트</a>
</p>

<p>
  <a href="https://github.com/lymvista/DeskDive/releases/tag/v0.3.0"><img alt="Release v0.3.0" src="https://img.shields.io/badge/release-v0.3.0-D94E28?style=flat-square"></a>
  <a href="../../LICENSE-MIT"><img alt="License: MIT OR Apache-2.0" src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-111214?style=flat-square"></a>
  <img alt="Rust 1.89+" src="https://img.shields.io/badge/rust-~17%20MB%20binary-111214?style=flat-square">
  <img alt="Platforms" src="https://img.shields.io/badge/platform-Linux%20|%20macOS%20|%20Windows-555555?style=flat-square">
  <a href="../../skills/deskdive/SKILL.md"><img alt="MCP stdio server" src="https://img.shields.io/badge/MCP-stdio%20server-111214?style=flat-square"></a>
</p>

<img alt="Google Chrome과 Excalidraw를 실기 제어하며 클릭 투과 HUD 캡처 제외, 위험 클릭 확인 게이트, 즉시 중지를 보여주는 DeskDive 데모" src="../../assets/deskdive-demo.gif" width="880">

<sub>Google Chrome + Excalidraw를 제어하는 Linux X11 실기 캡처입니다. 클릭 투과 HUD는 캡처 프레임에서 제외되며 캔버스 초기화 전 로컬 `Confirm action?` 확인, `10.74 ms` Stop 응답, `15.89 ms` Cancel 응답을 기록했습니다.</sub>

</div>

DeskDive는 Electron이나 내장 Chromium 없이 **~17 MB** 단일 네이티브 Rust 바이너리로 빌드됩니다. 로컬 데스크톱 계층은 모두 밀리초 단위로 동작하며 1080p 화면 캡처 **6 ms 미만**(`5.74 ms` p50), 실제 클릭 및 긴급 중지 **10~15 ms**(`10.74 ms`), 전체 데스크톱 제어 루프 **49 ms/step(약 20 actions/sec)**, RTX 4090에서 `Dexter-1-0.8B` 기반 로컬 GPU 포인터 제어를 **25 ms 미만/step(약 40 steps/sec)** 으로 처리합니다.

**어떤 모델이든**(`DeepSeek`, `Gemini 4 Live`, `Ollama`, 로컬 GPU 워커, OpenAI 호환 API) 연결할 수 있고, `deskdive mcp`를 Claude Code, Codex, Cursor, OpenCode에 바로 물릴 수 있습니다. 주요 활용 예시는 다음과 같습니다.

- 음성이나 텍스트로 열린 창 상태 확인, UI 오류 요약, 여러 앱에 걸친 양식 입력 요청.
- 코딩 에이전트에 MCP로 라이브 브라우저 화면을 연결해 레이아웃 버그 재현, 수정, 화면 재검증 수행.
- 로컬 `Ollama`와 로컬 Whisper STT(`openai-transcribe`) 조합으로 화면과 음성이 기기 밖으로 나가지 않는 완전 오프라인 실행.
- 작업 도중 물리 마우스나 키보드를 움직여 즉시 일시 정지하거나, 위험한 클릭을 로컬 `Confirm` 버튼 뒤에 잠금.

---

<a id="download"></a>
## 다운로드

### 코딩 에이전트에게 설치와 연결 맡기기

Claude Code, Codex, Cursor, OpenCode에 아래 문구를 붙여넣거나 `npx skills add lymvista/DeskDive`로 스킬을 먼저 설치하세요.

```text
Read https://raw.githubusercontent.com/lymvista/DeskDive/main/skills/deskdive/SKILL.md and set up DeskDive for me. Install the binary, run `deskdive doctor --json`, and add the `deskdive` stdio entry from `deskdive mcp --print-config` without modifying existing providers or environment variables.
```

### 직접 설치하거나 릴리스 바이너리 받기

```sh
# Linux 또는 macOS
curl -fsSL https://raw.githubusercontent.com/lymvista/DeskDive/main/scripts/install.sh | sh

# 소스 빌드 (Rust 1.89+)
cargo install --locked --git https://github.com/lymvista/DeskDive
```

```powershell
# Windows (PowerShell)
irm https://raw.githubusercontent.com/lymvista/DeskDive/main/scripts/install.ps1 | iex
```

[`v0.3.0` 릴리스](https://github.com/lymvista/DeskDive/releases/tag/v0.3.0) 직접 다운로드 ([`SHA256SUMS`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/SHA256SUMS) 제공).

| 플랫폼 | 직접 다운로드 | 타깃 트리플 |
| --- | --- | --- |
| Windows x64 | [`deskdive-x86_64-pc-windows-msvc.zip`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-x86_64-pc-windows-msvc.zip) | `x86_64-pc-windows-msvc` |
| macOS Apple Silicon | [`deskdive-aarch64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-aarch64-apple-darwin.tar.gz) | `aarch64-apple-darwin` |
| macOS Intel | [`deskdive-x86_64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-x86_64-apple-darwin.tar.gz) | `x86_64-apple-darwin` |
| Linux x86_64 | [`deskdive-x86_64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-x86_64-unknown-linux-gnu.tar.gz) | `x86_64-unknown-linux-gnu` |
| Linux ARM64 | [`deskdive-aarch64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-aarch64-unknown-linux-gnu.tar.gz) | `aarch64-unknown-linux-gnu` |

- **Windows 첫 실행**: 아직 Authenticode 서명이 적용되어 있지 않습니다. 필요 시 `SHA256SUMS`로 해시를 검증하고 SmartScreen 창이 뜨면 **추가 정보 -> 실행**을 선택하세요.
- **macOS 설정**: Gatekeeper 해제(`xattr -d com.apple.quarantine`), 화면 기록 및 손쉬운 사용 권한, 노치 배치, macOS 14+ `ScreenCaptureKit` 지원 내용은 [docs/macos.md](../../docs/macos.md)를 참고하세요.
- **Linux X11 / Wayland**: Linux X11 기준으로 실기 검증되며, XWayland가 있는 Wayland 데스크톱은 별도 설정 없이 동작합니다. `--features wayland` 캡처 안내는 [docs/wayland.md](../../docs/wayland.md)에 있습니다(`v0.3.0` Linux x86_64 바이너리는 Ubuntu 24.04 / `GLIBC 2.39` 기준 빌드).

---

<a id="quick-start"></a>
## 빠른 시작

### API 키 없이 먼저 점검하고 테스트하기

계정이나 API 키 없이도 디스플레이와 오디오 상태 확인, 로컬 MCP 설정 출력, 캡처 지연 측정을 바로 실행할 수 있습니다.

```sh
deskdive doctor --json
deskdive mcp --print-config
deskdive bench --output runs/local --json
```

### 모델 연결 및 실행

1. git 저장소 바깥의 로컬 경로에 API 키를 보관합니다(로컬 `Ollama` + [`alydeskai.example.toml`](../../alydeskai.example.toml)을 쓸 때는 이 단계를 건너뛰어도 됩니다).

   ```sh
   mkdir -p ~/.config/deskdive && chmod 700 ~/.config/deskdive
   printf 'GEMINI_API_KEY=...\nDEEPSEEK_API_KEY=...\n' > ~/.config/deskdive/env
   chmod 600 ~/.config/deskdive/env
   ```

2. 대화형 세션을 시작합니다.

   ```sh
   # 음성 + 화면 세션 (GEMINI_API_KEY가 있으면 Gemini 4 Live 사용)
   deskdive run

   # 마이크 없는 텍스트 세션 (DEEPSEEK_API_KEY가 있으면 DeepSeek 우선)
   deskdive run --text-only --prompt "Describe the active window."

   # 명시적 TOML 라우팅 (Ollama, DeepSeek fast/reason, 로컬 GPU 워커 또는 게이트웨이)
   alydeskai run --config alydeskai.example.toml
   ```

---

<a id="models-and-cost"></a>
## 모델과 비용

DeskDive 기본 런타임(`motor = "direct"`, `verify = "os"`)은 **CUDA 의존성이 전혀 없으며** AMD GPU, Apple Silicon, Intel 내장 그래픽, CPU 전용 환경에서 모두 실행됩니다. `engine/` 내 로컬 PyTorch 워커는 선택 사항입니다.

| 용도 | 권장 조합 | Skydive(월 `$100~$500`) 대비 비용 | 필요한 환경 변수 / 설정 |
| --- | --- | --- | --- |
| **무료 완전 오프라인** | 로컬 `Ollama` + 로컬 Whisper(`openai-transcribe`) + `direct` / `os` | **$0** (내 장비에서 실행, CUDA 불필요) | [`alydeskai.example.toml`](../../alydeskai.example.toml)의 `[profiles.*]`를 `127.0.0.1`로 지정 (로컬 키 불필요) |
| **저비용 일상 작업** | `DeepSeek`(`deepseek-chat` fast 또는 low reasoning) + `direct` / `os` | 일반적인 사용 기준 **시간당 수 센트** 수준 종량제 | `DEEPSEEK_API_KEY` |
| **실시간 음성 + 화면** | `Gemini 4 Live`(`models/gemini-4-live`) + `passthrough` | 라이브 세션 활성 중 **분당 API 과금** | `GEMINI_API_KEY` |
| **고속 로컬 GPU** | `Dexter-1-0.8B`(`24.83 ms` 포인터) + `VLX-Decide-1.0-2B` | API 비용 **$0** (VRAM 약 `3.1 GiB` / `5.7 GiB`) | 선택적 [`engine/dexter`](../../engine/dexter) 및 [`engine/vlx`](../../engine/vlx) (클라우드 플래너용 `OPENAI_API_KEY` / `DESKDIVE_ROUTER_KEY`) |

---

<a id="mcp"></a>
## 코딩 에이전트에서 MCP로 사용하기

`deskdive mcp`는 `stdin`/`stdout` 줄바꿈 구분 JSON-RPC를 통해 데스크톱 관찰, 게이트 적용 액션, 오버레이 도구를 제공합니다(HUD 알약 표시 없이 도구만 쓰려면 `deskdive mcp --headless`를 넘기세요). `deskdive mcp --print-config`를 실행하면 실제 바이너리 경로가 출력됩니다.

- **OpenCode**: `deskdive mcp --print-config`가 출력하는 `mcp.servers.deskdive` 블록을 그대로 붙여넣습니다.
- **Claude Code(`.mcp.json`) / Cursor(`.cursor/mcp.json`)**:
  ```json
  { "mcpServers": { "deskdive": { "command": "/abs/path/to/deskdive", "args": ["mcp"] } } }
  ```
- **Codex(`~/.codex/config.toml`)**:
  ```toml
  [mcp_servers.deskdive]
  command = "/abs/path/to/deskdive"
  args = ["mcp"]
  ```

| MCP 도구 | 역할 |
| --- | --- |
| `desktop_observe` | HUD가 제외된 PNG 스크린샷과 디스플레이 기하 정보를 캡처합니다(`monitor_id`, `max_size` 선택). |
| `desktop_act` | 포인터/키/대기 동작 또는 시맨틱 업데이트를 실행합니다(`envelope`로 오래된 좌표 차단, 위험 클릭은 `Confirm` 대기). |
| `overlay_annotate` | 클릭 투과 하이라이트(`circle`, `box`, `arrow`, `label`)를 그리거나 빈 목록으로 지웁니다. |
| `session_status` | 현재 제어 상태(`Active`, `Paused`, `Reviewing` 등)와 리비전 카운터를 조회합니다. |
| `session_stop` | 자동화를 중지하고 눌린 키/버튼을 해제하며 대기 중인 오디오를 즉시 비웁니다. |

---

<a id="safety"></a>
## 안전 제어와 기기 밖 전송 범위

- **물리 입력 즉시 우선**: 물리 마우스가 데드밴드를 넘어 움직이거나 키보드를 누르면 자동 실행이 즉시 일시 정지됩니다.
- **밀리초 킬 스위치**: `Escape`를 두 번 누르거나 HUD `Stop`을 클릭하면 세션을 종료하고 눌린 입력을 해제합니다(실측 `10.74 ms`).
- **로컬 `Confirm` 잠금**: 파괴적 클릭은 `Reviewing` 상태에서 멈추며 사용자가 데스크톱 오버레이의 `Confirm`을 직접 클릭할 때까지 실행되지 않습니다. MCP 호출이나 합성 입력으로는 우회할 수 없습니다.
- **HUD 제외**: 플로팅 오버레이는 DeskDive 자체 스크린샷 프레임에서 자동으로 제외됩니다.

| 모드 | 외부로 나가는 데이터 | 전송 대상 | 시점 |
| --- | --- | --- | --- |
| `deskdive doctor` / `bench` (로컬) | 없음 | 로컬 장비만 사용 (`doctor`는 설정된 호스트 TCP 연결만 점검) | 로컬 명령 실행 시 |
| 로컬 `Ollama` + Whisper + `os` | 없음 | 사용자가 지정한 `127.0.0.1` / LAN 주소 | 활성 명령 실행 중만 |
| 클라우드 턴 방식 (`DeepSeek` / OpenAI 호환) | HUD 제외 스크린샷 + 텍스트 프롬프트/기록 | 설정된 API 엔드포인트 | 명령을 제출한 턴마다 1회 |
| 실시간 음성 + 화면 (`Gemini 4 Live`) | 마이크 PCM 오디오 + 주기적 스크린샷 | Google Gemini Live API | 라이브 세션 동안 연속 스트리밍 |

> [!IMPORTANT]
> **Gemini Live** 실행 중에는 마이크 오디오와 주기적 화면 캡처가 지속적으로 전송됩니다. 민감한 정보가 열린 창은 미리 닫고, `Escape` 두 번 또는 `Stop` 클릭으로 전송을 즉시 끊으세요. 로컬 `Ollama` + Whisper 구성은 화면과 음성을 외부로 보내지 않습니다.

---

<a id="works"></a>
## 동작 구조

![캡처, 플래너/라우터, 안전 게이트, 로컬 실행기로 구성된 DeskDive 4단계 루프](../../assets/deskdive-how-it-works.png)

기존 스크린샷 루프는 클릭할 때마다 클라우드 응답을 기다리며 멈춥니다. DeskDive는 모델 라우팅을 [`alydeskai.example.toml`](../../alydeskai.example.toml)에서 자유롭게 교체할 수 있게 두면서 화면 캡처, OS 창 포커스 확인, 안전 게이트를 모두 Rust 로컬 스레드에서 처리합니다.

---

<a id="compare"></a>
## DeskDive vs OpenAI Skydive

![2026년 12월 기준 DeskDive와 OpenAI Skydive 비교](../../assets/deskdive-benchmarks.png)

*2026년 12월 기준 비교 내용입니다.*

| 항목 | DeskDive | OpenAI Skydive |
| --- | --- | --- |
| **라이선스** | `MIT OR Apache-2.0` | 독점 상용 |
| **모델** | **모든 모델 지원** (`DeepSeek`, `Gemini 4 Live`, `Ollama`, OpenAI 호환 API, 선택적 CUDA `Dexter` / `VLX`) | OpenAI 모델 전용 |
| **지원 플랫폼** | Linux(X11 실기 검증, Wayland 기능 플래그 지원), Windows, macOS | macOS ChatGPT 데스크톱 앱 전용 |
| **비용과 제한** | **~17 MB** 단일 바이너리, 로컬 무료 또는 사용자 API 키 지참 | ChatGPT Pro(월 `$100~$500`) 또는 Business Premium(월 `$125`), 주간 한도 적용, EEA/영국/스위스 개인 Pro 제외 |
| **MCP와 스크립팅** | 네이티브 `deskdive mcp` stdio JSON-RPC 서버 + `doctor --json` + `bench --json` | 일반 소비자용 데스크톱 UI |
| **안전 제어** | 물리 마우스/키보드 즉시 개입, `Escape` 두 번 / `Stop` (`10.74 ms`), MCP로 우회 불가한 로컬 `Confirm` | ChatGPT 데스크톱 앱 내부 관리 |

---

<a id="benchmarks"></a>
## 실측 벤치마크

Linux X11(`kernel 5.15.0-204-generic`, 드라이버 `615.71.09`) 환경의 **Intel Core i9-14900KF (24c/32t) + NVIDIA RTX 4090 (24 GiB VRAM)** 에서 `deskdive bench --output runs/...` 및 실제 데스크톱 캡처로 측정한 수치입니다.

| 측정 항목 | 조건 | 결과 |
| --- | --- | --- |
| 릴리스 바이너리 크기 (`v0.3.0` Linux x86_64) | Release ELF (`deskdive-x86_64-unknown-linux-gnu`) | **17,913,624 bytes (17.1 MiB)** |
| 라이브 `1920x1080` 화면 캡처 (`MIT-SHM`) | 실제 X11 데스크톱 (`n = 20`) | **5.74 ms p50** / 8.71 ms p95 |
| OS 창 포커스 조건 검사 (`FocusChanged`) | 활성 X11 디스플레이 (`n = 19`) | **2.3 us p50** (`0.0023 ms`) |
| 격리된 `os_gui_20` 제어 루프 | `1280x720` Xvfb (`n = 20`) | **49.32 ms p50** (약 20 actions/sec) / 78.09 ms p95 |
| 실제 Chrome + Excalidraw HUD `Stop` 응답 | `1440x900`, 30 fps 라이브 데모 (`284` 프레임) | **10.74 ms** (`Cancel` 응답 **15.89 ms**) |
| `SteelmanLabs/Dexter-1-0.8B` (`engine/dexter`) | RTX 4090 (`3,082 MiB` 피크 VRAM) | 콜드 RTT **40.97 ms** -> 페어 캐시 **24.83 ms** (**-39.4%**, 약 40 steps/sec), 웜 핸드셰이크 **41.79 ms** |
| `omlab/VLX-Decide-1.0-2B` (`engine/vlx`) | RTX 4090 (`5,700 MiB` 피크 VRAM) | **403.71 ms p50** (닫힌 대화상자 및 변화 없는 UI **12/12** 정확도) |
| `deepseek-chat` (`fast` / `reason` low thinking) | API 세션 (`n = 5`) | **1,358.83 ms p50** TTFT (fast) / **1,489.22 ms p50** TTFT (`thinking=true`, `low`) |
| `models/gemini-4-live` (16 kHz 입력 / 24 kHz 출력) | 양방향 WebSocket | 텍스트 프롬프트 setup `1,622.71 ms`, 첫 오디오 `2,426.12 ms` / 음성 프롬프트 setup `1,281.46 ms`, 첫 오디오 `2,983.55 ms` |

---

<a id="roadmap"></a>
## 로드맵과 아키텍처 메모

`v0.3.0`에는 로컬 동작감과 플랫폼 호환성을 다듬은 변경 사항이 모두 반영되었습니다. 이징 포인터 이동, Holo `norm1000` 좌표 디코딩, `engine/grounder/serve.py --device`, X11 컴포지터 HUD 캡처 제외, 5단계 애니메이션 오버레이 및 `--hud-scale`, Windows 노트북용 `SpeechOnset` 개선, 턴 조기 종료 및 Gemini Live 프레임 병합, macOS 14+ `ScreenCaptureKit`, Win32 Unicode 입력 속도 제어, `mcp --headless`, `openai-responses` 어댑터, Ubuntu 24.04(`GLIBC 2.39`) 기준 Linux x86_64 릴리스 빌드가 포함됩니다.

다음 단계에서는 턴 기반 HTTP 정지 이미지 왕복을 줄이는 프로토콜 실험(클릭 영역 ROI 델타, 활성 모니터 제한, 로컬 추론용 지속 세션 및 KV 캐시 친화적 구성, 경량 OS 상태 첨부), 물리 개입 및 로컬 `Confirm` 안전 경계를 유지하면서 확인 마찰을 줄이고 개입 템포를 조절하는 실험, 그리고 Wayland / macOS / Windows 지원을 이어갈 예정입니다. 자세한 내용은 [설계 메모 (한국어)](https://lymvista.github.io/DeskDive/notes/v0-3-and-protocol/ko/)와 [GitHub Discussions](https://github.com/lymvista/DeskDive/discussions)에서 확인할 수 있습니다.

---

<a id="faq"></a>
## FAQ

**DeskDive를 실행하려면 NVIDIA GPU나 CUDA가 반드시 필요한가요?**
아니요. 기본 포인터 제어(`motor = "direct"`)와 검증(`verify = "os"`)은 CUDA 없이 AMD GPU, Apple Silicon, CPU 전용 환경에서도 DeepSeek, Gemini, Ollama와 함께 동작합니다. CUDA(`--device cuda:0`)는 `engine/dexter` 또는 `engine/vlx`의 선택적 Python 워커를 쓸 때만 필요합니다.

**macOS나 ChatGPT Pro 구독이 필요한가요?**
아니요. DeskDive는 Linux, Windows, macOS용 독립 바이너리를 제공하며 `~/.config/deskdive/env`나 TOML 파일에 지정한 로컬 모델 또는 API 키로 동작합니다.

**플랫폼 가이드와 기여 문서는 어디에서 보나요?**
- 플랫폼 가이드: [macOS 가이드](../../docs/macos.md) · [Linux Wayland & X11 가이드](../../docs/wayland.md) · [웹사이트](https://lymvista.github.io/DeskDive/) · [AI 인덱스 `llms.txt`](../../llms.txt)
- 커뮤니티와 거버넌스: [GitHub Discussions](https://github.com/lymvista/DeskDive/discussions) · [CONTRIBUTING.md](../../CONTRIBUTING.md) · [GOVERNANCE.md](../../GOVERNANCE.md) · [SECURITY.md](../../SECURITY.md)
- 출처와 라이선스: [NOTICE](../../NOTICE) · [THIRD_PARTY_LICENSES/](../../THIRD_PARTY_LICENSES) · [`MIT`](../../LICENSE-MIT) OR [`Apache-2.0`](../../LICENSE-APACHE)
