> **AlyDeskAi fork notice:** This translated page is inherited from upstream DeskDive and may still reference upstream downloads/installers. Do NOT install from upstream links below; AlyDeskAi has no published releases yet — build from this fork with `cargo build --release --locked`. See the English README for current, security-reviewed instructions.

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../assets/deskdive-logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="../../assets/deskdive-logo-light.png">
  <img alt="DeskDive" src="../../assets/deskdive-logo-light.png" width="320">
</picture>

# DeskDive

**~17 MB のネイティブ Rust 製 OpenAI Skydive オープンソース代替。任意のモデルでミリ秒単位のローカル操作を実現します。**

<p>
  <a href="../../README.md">English</a> |
  <a href="../../README.zh-CN.md">简体中文</a> |
  日本語 |
  <a href="./README.ko.md">한국어</a> |
  <a href="./README.es.md">Español</a> |
  <a href="./README.pt-BR.md">Português</a>
</p>

<p>
  <a href="#download">ダウンロード</a> ·
  <a href="#quick-start">クイックスタート</a> ·
  <a href="#models-and-cost">モデルとコスト</a> ·
  <a href="#mcp">MCP 連携</a> ·
  <a href="#safety">安全性と送信データ</a> ·
  <a href="#benchmarks">実測ベンチマーク</a> ·
  <a href="#faq">FAQ</a>
</p>

<p>
  <a href="https://github.com/lymvista/DeskDive/discussions">Discussions</a> ·
  <a href="../../CONTRIBUTING.md">コントリビュート</a> ·
  <a href="../../GOVERNANCE.md">ガバナンス</a> ·
  <a href="../../SECURITY.md">セキュリティ</a> ·
  <a href="https://lymvista.github.io/DeskDive/">公式サイト</a> ·
  <a href="https://lymvista.github.io/DeskDive/notes/v0-3-and-protocol/ja/">設計メモ</a>
</p>

<p>
  <a href="https://github.com/lymvista/DeskDive/releases/tag/v0.3.0"><img alt="Release v0.3.0" src="https://img.shields.io/badge/release-v0.3.0-D94E28?style=flat-square"></a>
  <a href="../../LICENSE-MIT"><img alt="License: MIT OR Apache-2.0" src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-111214?style=flat-square"></a>
  <img alt="Rust 1.89+" src="https://img.shields.io/badge/rust-~17%20MB%20binary-111214?style=flat-square">
  <img alt="Platforms" src="https://img.shields.io/badge/platform-Linux%20|%20macOS%20|%20Windows-555555?style=flat-square">
  <a href="../../skills/deskdive/SKILL.md"><img alt="MCP stdio server" src="https://img.shields.io/badge/MCP-stdio%20server-111214?style=flat-square"></a>
</p>

<img alt="Google Chrome と Excalidraw を操作し、HUD のキャプチャ除外・破壊的操作の確認ゲート・即時停止を実機収録した DeskDive デモ" src="../../assets/deskdive-demo.gif" width="880">

<sub>Google Chrome + Excalidraw を操作する Linux X11 実機キャプチャ。クリックスルー HUD をフレームから除外し、キャンバス初期化前の明示的な `Confirm action?` 確認ゲート、`10.74 ms` の Stop 応答、`15.89 ms` の Cancel 応答を記録しています。</sub>

</div>

DeskDive は Electron や組み込み Chromium を持たない、わずか **~17 MB** の単一ネイティブ Rust バイナリにコンパイルされます。ローカル側のデスクトップ処理はすべてミリ秒単位で動作し、1080p キャプチャは **6 ms 未満**（`5.74 ms` p50）、実機クリックと緊急停止は **10〜15 ms**（`10.74 ms`）、完全なデスクトップ制御ループは **49 ms/step（約 20 actions/sec）**、RTX 4090 上で `Dexter-1-0.8B` を使ったローカル GPU ポインタ制御は **25 ms 未満/step（約 40 steps/sec）** に達します。

**任意のモデル**（`DeepSeek`、`Gemini 4 Live`、`Ollama`、ローカル GPU ワーカー、任意の OpenAI 互換 API）を自由に選べるほか、`deskdive mcp` を Claude Code、Codex、Cursor、OpenCode にそのまま接続できます。主な日常用途は以下の通りです。

- 音声またはテキストで、開いているウィンドウの確認、UI エラーの要約、アプリをまたいだフォーム入力を指示する。
- MCP 経由でコーディングエージェントにライブブラウザを見せ、レイアウトの不具合を再現・修正・再確認させる。
- ローカルの `Ollama` とローカル Whisper STT（`openai-transcribe`）で完全オフライン実行し、画面や音声を一切外部に出さない。
- 作業中でも物理マウスやキーボードに触れるだけで即座に一時停止し、破壊的クリックはローカルの `Confirm` ボタンでロックする。

---

<a id="download"></a>
## ダウンロード

### コーディングエージェントにインストールと配線を任せる

Claude Code、Codex、Cursor、OpenCode にそのまま貼り付けるか、`npx skills add lymvista/DeskDive` でスキルを導入してください。

```text
Read https://raw.githubusercontent.com/lymvista/DeskDive/main/skills/deskdive/SKILL.md and set up DeskDive for me. Install the binary, run `deskdive doctor --json`, and add the `deskdive` stdio entry from `deskdive mcp --print-config` without modifying existing providers or environment variables.
```

### 直接インストールまたはリリースバイナリを取得

```sh
# Linux または macOS
curl -fsSL https://raw.githubusercontent.com/lymvista/DeskDive/main/scripts/install.sh | sh

# ソースからビルド（Rust 1.89+）
cargo install --locked --git https://github.com/lymvista/DeskDive
```

```powershell
# Windows (PowerShell)
irm https://raw.githubusercontent.com/lymvista/DeskDive/main/scripts/install.ps1 | iex
```

[`v0.3.0` リリース](https://github.com/lymvista/DeskDive/releases/tag/v0.3.0) 直接ダウンロード（[`SHA256SUMS`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/SHA256SUMS) 付属）。

| プラットフォーム | 直接ダウンロード | ターゲットトリプル |
| --- | --- | --- |
| Windows x64 | [`deskdive-x86_64-pc-windows-msvc.zip`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-x86_64-pc-windows-msvc.zip) | `x86_64-pc-windows-msvc` |
| macOS Apple Silicon | [`deskdive-aarch64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-aarch64-apple-darwin.tar.gz) | `aarch64-apple-darwin` |
| macOS Intel | [`deskdive-x86_64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-x86_64-apple-darwin.tar.gz) | `x86_64-apple-darwin` |
| Linux x86_64 | [`deskdive-x86_64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-x86_64-unknown-linux-gnu.tar.gz) | `x86_64-unknown-linux-gnu` |
| Linux ARM64 | [`deskdive-aarch64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-aarch64-unknown-linux-gnu.tar.gz) | `aarch64-unknown-linux-gnu` |

- **Windows 初回起動**: 現時点でバイナリに Authenticode 署名はありません。必要に応じて `SHA256SUMS` を照合し、SmartScreen が表示された場合は「詳細情報 -> 実行」をクリックしてください。
- **macOS セットアップ**: Gatekeeper 解除（`xattr -d com.apple.quarantine`）、画面収録・アクセシビリティ権限、ノッチ領域の配置、macOS 14+ `ScreenCaptureKit` については [docs/macos.md](../../docs/macos.md) を参照してください。
- **Linux X11 / Wayland**: 主に Linux X11 で実機検証しています。XWayland を備えた Wayland デスクトップはそのまま動作し、`--features wayland` によるキャプチャ仕様は [docs/wayland.md](../../docs/wayland.md) にまとめています（`v0.3.0` の Linux x86_64 ビルドは Ubuntu 24.04 / `GLIBC 2.39` 基準）。

---

<a id="quick-start"></a>
## クイックスタート

### API キーなしで動作診断と体験を試す

アカウントもキーも不要で、ディスプレイと音声の準備状況、ローカル MCP 設定出力、ローカルキャプチャの計測を実行できます。

```sh
deskdive doctor --json
deskdive mcp --print-config
deskdive bench --output runs/local --json
```

### モデルを接続して起動する

1. Git 管理外のローカルディレクトリに API キーを保存します（ローカルの `Ollama` と [`alydeskai.example.toml`](../../alydeskai.example.toml) を使う場合はこの手順を省略できます）。

   ```sh
   mkdir -p ~/.config/deskdive && chmod 700 ~/.config/deskdive
   printf 'GEMINI_API_KEY=...\nDEEPSEEK_API_KEY=...\n' > ~/.config/deskdive/env
   chmod 600 ~/.config/deskdive/env
   ```

2. 対話セッションを開始します。

   ```sh
   # 音声 + 画面セッション（GEMINI_API_KEY 設定時は Gemini 4 Live を使用）
   deskdive run

   # マイクを使わないテキストセッション（DEEPSEEK_API_KEY 設定時は DeepSeek を優先）
   deskdive run --text-only --prompt "Describe the active window."

   # 明示的な TOML ルーティング（Ollama、DeepSeek 高速/推論、ローカル GPU、ゲートウェイ）
   alydeskai run --config alydeskai.example.toml
   ```

---

<a id="models-and-cost"></a>
## モデルとコスト

DeskDive の既定ランタイム（`motor = "direct"`, `verify = "os"`）は **CUDA 不要** で、AMD GPU、Apple Silicon、Intel 内蔵 GPU、CPU のみのマシンでも動作します。`engine/` 配下のローカル PyTorch ワーカーは完全に任意オプションです。

| 用途 | 推奨構成 | Skydive（月額 `$100〜$500`）とのコスト比較 | 必要な環境変数 / 設定 |
| --- | --- | --- | --- |
| **完全無料・オフライン** | ローカル `Ollama` + ローカル Whisper（`openai-transcribe`）+ `direct` / `os` | **$0**（自分の環境で動作、CUDA 不要） | [`alydeskai.example.toml`](../../alydeskai.example.toml) の `[profiles.*]` を `127.0.0.1` に向ける（キー不要） |
| **低コストな常用構成** | `DeepSeek`（`deepseek-chat` 高速または低思考モード）+ `direct` / `os` | 通常のトークン消費で **1 時間あたり数セント程度**（従量課金） | `DEEPSEEK_API_KEY` |
| **リアルタイム音声 + 画面** | `Gemini 4 Live`（`models/gemini-4-live`）+ `passthrough` | ライブ接続中のみ **分単位の API 課金** | `GEMINI_API_KEY` |
| **高速ローカル GPU** | `Dexter-1-0.8B`（`24.83 ms` ポインタ）+ `VLX-Decide-1.0-2B` | API 料金 **$0**（VRAM 約 `3.1 GiB` / `5.7 GiB`） | 任意の [`engine/dexter`](../../engine/dexter) と [`engine/vlx`](../../engine/vlx)（クラウド計画用 `OPENAI_API_KEY` / `DESKDIVE_ROUTER_KEY`） |

---

<a id="mcp"></a>
## コーディングエージェントから MCP で使う

`deskdive mcp` は `stdin`/`stdout` 上の改行区切り JSON-RPC でデスクトップ観測、安全確認付き操作、オーバーレイを提供します（HUD ピルを出さずにデスクトップツールだけ使う場合は `deskdive mcp --headless` を指定します）。`deskdive mcp --print-config` を実行すると解決済みバイナリパスが出力されます。

- **OpenCode**: `deskdive mcp --print-config` が出力する `mcp.servers.deskdive` ブロックを貼り付けます。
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

| MCP ツール | 役割 |
| --- | --- |
| `desktop_observe` | HUD を除外した PNG スクリーンショットとディスプレイ幾何情報を取得します（`monitor_id`、`max_size` は任意）。 |
| `desktop_act` | ポインタ・キーボード・待機操作またはセマンティック更新を 1 つ実行します（`envelope` で古い座標を拒否し、破壊的クリックは `Confirm` で停止）。 |
| `overlay_annotate` | クリックスルーのハイライト注釈（`circle`、`box`、`arrow`、`label`）を描画します。空リストで消去します。 |
| `session_status` | 現在の制御状態（`Active`、`Paused`、`Reviewing` など）とリビジョンカウンタを読み取ります。 |
| `session_stop` | 自動操作を停止し、押下中のキー・ボタンを解放して保留中の音声を即座に破棄します。 |

---

<a id="safety"></a>
## 安全性と送信データ

- **物理操作による即時奪還**: 物理マウスがデッドバンドを超えて動くかキーを押すと、即座に自動操作が一時停止します。
- **即時キルスイッチ**: `Escape` キーを 2 回押すか HUD の `Stop` をクリックすると、実行を終了して保持中の入力を解放します（実測 `10.74 ms`）。
- **ローカル `Confirm` ロック**: 破壊的クリックは `Reviewing` 状態で凍結し、ユーザーがデスクトップ上のオーバーレイで物理的に `Confirm` を押すまで進みません。MCP 呼び出しや合成入力では解除できません。
- **HUD 除外**: フローティングオーバーレイは DeskDive 自身のスクリーンショットフレームから除外されます。

| モード | 外部へ送信されるデータ | 送信先 | タイミング |
| --- | --- | --- | --- |
| `deskdive doctor` / `bench`（ローカル） | なし | ローカルマシン内のみ（`doctor` は設定ホストへの TCP 到達性のみ確認） | ローカルコマンド実行時 |
| ローカル `Ollama` + Whisper + `os` | なし | 設定した `127.0.0.1` / LAN エンドポイント | コマンド実行中のみ |
| クラウドターン制（`DeepSeek` / OpenAI 互換） | HUD 除外済みスクリーンショット + テキスト指示と履歴 | 設定した API エンドポイント | 指示を送信する各ターンごと |
| ライブ音声 + 画面（`Gemini 4 Live`） | マイク PCM 音声 + 定期スクリーンショット | Google Gemini Live API | ライブセッション接続中に連続送信 |

> [!IMPORTANT]
> **Gemini Live** の実行中はマイク音声と定期的な画面キャプチャが連続送信されます。機密情報を含むウィンドウは事前に閉じ、すぐ止めたいときは `Escape` を 2 回押すか `Stop` をクリックしてください。ローカル `Ollama` + Whisper 構成では画面も音声も端末外へ送信しません。

---

<a id="works"></a>
## 仕組み

![キャプチャ・プランナー/ルーター・安全ゲート・ローカル実行からなる DeskDive の 4 ステップループ](../../assets/deskdive-how-it-works.png)

従来のスクリーンショット往復ループはクリックのたびにクラウド応答待ちで止まります。DeskDive は [`alydeskai.example.toml`](../../alydeskai.example.toml) でモデルルーティングを切り替えられるようにしつつ、画面キャプチャ、OS ウィンドウフォーカス確認、安全ゲートをすべて Rust でローカル実行します。

---

<a id="compare"></a>
## DeskDive vs OpenAI Skydive

![2026 年 12 月時点の DeskDive と OpenAI Skydive 比較](../../assets/deskdive-benchmarks.png)

*2026 年 12 月時点の比較情報です。*

| 項目 | DeskDive | OpenAI Skydive |
| --- | --- | --- |
| **ライセンス** | `MIT OR Apache-2.0` | プロプライエタリ |
| **モデル** | **任意のモデル**（`DeepSeek`、`Gemini 4 Live`、`Ollama`、OpenAI 互換 API、任意で CUDA `Dexter` / `VLX`） | OpenAI モデルのみ |
| **対応 OS** | Linux（X11 実機検証済み、Wayland は機能フラグ付き）、Windows、macOS | macOS 版 ChatGPT デスクトップアプリのみ |
| **価格と制限** | **~17 MB** 単一バイナリ、ローカル無料または自前の API キーを使用 | ChatGPT Pro（月額 `$100〜$500`）または Business Premium（月額 `$125`）、週間上限あり、個人向け Pro は EEA/英国/スイス対象外 |
| **MCP と自動化** | ネイティブ `deskdive mcp` stdio JSON-RPC サーバー + `doctor --json` + `bench --json` | 一般向けデスクトップ UI |
| **安全制御** | 物理マウス/キー奪還、`Escape` 2 回 / `Stop`（`10.74 ms`）、MCP からバイパス不可のローカル `Confirm` | ChatGPT デスクトップアプリ内で管理 |

---

<a id="benchmarks"></a>
## 実測ベンチマーク

Linux X11（`kernel 5.15.0-204-generic`、ドライバ `615.71.09`）を搭載した **Intel Core i9-14900KF (24c/32t) + NVIDIA RTX 4090 (24 GiB VRAM)** 上で `deskdive bench --output runs/...` および実機デスクトップ録画により計測した値です。

| 計測項目 | 条件 | 結果 |
| --- | --- | --- |
| リリースバイナリサイズ（`v0.3.0` Linux x86_64） | Release ELF（`deskdive-x86_64-unknown-linux-gnu`） | **17,913,624 bytes (17.1 MiB)** |
| ライブ `1920x1080` キャプチャ（`MIT-SHM`） | 実機 X11 デスクトップ（`n = 20`） | **5.74 ms p50** / 8.71 ms p95 |
| OS ウィンドウフォーカス判定（`FocusChanged`） | アクティブな X11 ディスプレイ（`n = 19`） | **2.3 us p50**（`0.0023 ms`） |
| 隔離環境 `os_gui_20` 制御ループ | `1280x720` Xvfb（`n = 20`） | **49.32 ms p50**（約 20 actions/sec）/ 78.09 ms p95 |
| 実機 Chrome + Excalidraw HUD `Stop` 応答 | `1440x900`、30 fps ライブデモ（`284` フレーム） | **10.74 ms**（`Cancel` 応答 **15.89 ms**） |
| `SteelmanLabs/Dexter-1-0.8B`（`engine/dexter`） | RTX 4090（ピーク VRAM `3,082 MiB`） | コールド RTT **40.97 ms** -> ペアキャッシュ **24.83 ms**（**-39.4%**、約 40 steps/sec）、ウォームハンドシェイク **41.79 ms** |
| `omlab/VLX-Decide-1.0-2B`（`engine/vlx`） | RTX 4090（ピーク VRAM `5,700 MiB`） | **403.71 ms p50**（閉じたダイアログと未変化 UI で **12/12** 判定精度） |
| `deepseek-chat`（`fast` / `reason` 低思考） | API セッション（`n = 5`） | **1,358.83 ms p50** TTFT (fast) / **1,489.22 ms p50** TTFT (`thinking=true`, `low`) |
| `models/gemini-4-live`（16 kHz 入力 / 24 kHz 出力） | 双方向 WebSocket | テキスト入力 setup `1,622.71 ms`、初回音声 `2,426.12 ms` / 音声入力 setup `1,281.46 ms`、初回音声 `2,983.55 ms` |

---

<a id="roadmap"></a>
## ロードマップと設計メモ

`v0.3.0` ではローカル動作の体感改善と各 OS 向けの修正を取り込みました。イージング付きポインタ移動、Holo `norm1000` 座標デコード、`engine/grounder/serve.py --device`、X11 コンポジタによる HUD キャプチャ除外、5 段階アニメオーバーレイと `--hud-scale`、Windows 向け `SpeechOnset` 再実装、ツール呼び出し改善と Gemini Live フレーム統合、macOS 14+ `ScreenCaptureKit`、Win32 Unicode 入力ペーシング、`mcp --headless`、`openai-responses` アダプター、Ubuntu 24.04（`GLIBC 2.39`）基準の Linux x86_64 ビルドが含まれます。

次のサイクルでは、ターン制 HTTP の静止画往復を減らすプロトコル実験（クリック周辺の差分 ROI 転送、アクティブモニター限定、ローカル推論向けの持続セッションと KV キャッシュ向け構成、軽量 OS 状態の付与）、物理奪還とローカル `Confirm` の安全境界を保った確認負荷の軽減と介入テンポ調整、コミュニティとの Wayland / macOS / Windows 対応を進めます。詳細は [設計メモ（日本語）](https://lymvista.github.io/DeskDive/notes/v0-3-and-protocol/ja/) と [GitHub Discussions](https://github.com/lymvista/DeskDive/discussions) をご覧ください。

---

<a id="faq"></a>
## FAQ

**DeskDive には NVIDIA GPU や CUDA が必須ですか。**
不要です。標準のポインタ実行（`motor = "direct"`）と検証（`verify = "os"`）は CUDA なしで AMD GPU、Apple Silicon、CPU のみのマシンでも DeepSeek、Gemini、Ollama と組み合わせて動作します。CUDA（`--device cuda:0`）は `engine/dexter` や `engine/vlx` の Python ワーカーを動かしたい場合にのみ関係します。

**macOS や ChatGPT Pro のサブスクリプションは必要ですか。**
いいえ。DeskDive は Linux、Windows、macOS 向けの単体ビルドを提供しており、`~/.config/deskdive/env` や TOML で設定した任意のローカルモデルまたは API キーで動作します。

**プラットフォーム別ガイドやコントリビューション資料はどこにありますか。**
- プラットフォームガイド: [macOS ガイド](../../docs/macos.md) · [Linux Wayland & X11 ガイド](../../docs/wayland.md) · [公式サイト](https://lymvista.github.io/DeskDive/) · [AI インデックス `llms.txt`](../../llms.txt)
- コミュニティとガバナンス: [GitHub Discussions](https://github.com/lymvista/DeskDive/discussions) · [CONTRIBUTING.md](../../CONTRIBUTING.md) · [GOVERNANCE.md](../../GOVERNANCE.md) · [SECURITY.md](../../SECURITY.md)
- クレジットとライセンス: [NOTICE](../../NOTICE) · [THIRD_PARTY_LICENSES/](../../THIRD_PARTY_LICENSES) · [`MIT`](../../LICENSE-MIT) OR [`Apache-2.0`](../../LICENSE-APACHE)
