> **AlyDeskAi fork notice:** This translated page is inherited from upstream DeskDive and may still reference upstream downloads/installers. Do NOT install from upstream links below; AlyDeskAi has no published releases yet — build from this fork with `cargo build --release --locked`. See the English README for current, security-reviewed instructions.

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../assets/deskdive-logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="../../assets/deskdive-logo-light.png">
  <img alt="DeskDive" src="../../assets/deskdive-logo-light.png" width="320">
</picture>

# DeskDive

**Alternativa open-source em Rust nativo de ~17 MB ao OpenAI Skydive. Cliques locais em milissegundos com qualquer modelo.**

<p>
  <a href="../../README.md">English</a> |
  <a href="../../README.zh-CN.md">简体中文</a> |
  <a href="./README.ja.md">日本語</a> |
  <a href="./README.ko.md">한국어</a> |
  <a href="./README.es.md">Español</a> |
  Português
</p>

<p>
  <a href="#download">Download</a> ·
  <a href="#quick-start">Início rápido</a> ·
  <a href="#models-and-cost">Modelos e Custo</a> ·
  <a href="#mcp">MCP</a> ·
  <a href="#safety">Segurança</a> ·
  <a href="#benchmarks">Benchmarks</a> ·
  <a href="#faq">FAQ</a>
</p>

<p>
  <a href="https://github.com/lymvista/DeskDive/discussions">Discussions</a> ·
  <a href="../../CONTRIBUTING.md">Contribuir</a> ·
  <a href="../../GOVERNANCE.md">Governança</a> ·
  <a href="../../SECURITY.md">Segurança</a> ·
  <a href="https://lymvista.github.io/DeskDive/">Site</a> ·
  <a href="https://lymvista.github.io/DeskDive/notes/v0-3-and-protocol/pt-br/">Notas técnicas</a>
</p>

<p>
  <a href="https://github.com/lymvista/DeskDive/releases/tag/v0.3.0"><img alt="Release v0.3.0" src="https://img.shields.io/badge/release-v0.3.0-D94E28?style=flat-square"></a>
  <a href="../../LICENSE-MIT"><img alt="License: MIT OR Apache-2.0" src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-111214?style=flat-square"></a>
  <img alt="Rust 1.89+" src="https://img.shields.io/badge/rust-~17%20MB%20binary-111214?style=flat-square">
  <img alt="Platforms" src="https://img.shields.io/badge/platform-Linux%20|%20macOS%20|%20Windows-555555?style=flat-square">
  <a href="../../skills/deskdive/SKILL.md"><img alt="MCP stdio server" src="https://img.shields.io/badge/MCP-stdio%20server-111214?style=flat-square"></a>
</p>

<img alt="Captura real do DeskDive controlando Google Chrome e Excalidraw com exclusão do HUD na captura, trava destrutiva Confirm e parada instantânea" src="../../assets/deskdive-demo.gif" width="880">

<sub>Captura em tempo real no X11 controlando Google Chrome + Excalidraw: HUD clicável através da tela excluído dos quadros, confirmação explícita `Confirm action?` antes de limpar a tela, resposta de Stop em `10.74 ms` e Cancel em `15.89 ms`.</sub>

</div>

O DeskDive compila para um único binário nativo em Rust de **~17 MB** sem Electron ou Chromium embutido. As operações locais rodam em milissegundos: captura 1080p em **menos de 6 ms** (`5.74 ms` p50), cliques reais na área de trabalho e parada de emergência em **10–15 ms** (`10.74 ms`), ciclos completos de controle em **49 ms/passo (~20 ações/s)** e controle local de ponteiro em GPU com `Dexter-1-0.8B` em **menos de 25 ms/passo (~40 passos/s)** em uma RTX 4090.

Use **qualquer modelo** (`DeepSeek`, `Gemini 4 Live`, `Ollama`, workers locais em GPU ou qualquer API compatível com OpenAI), ou conecte `deskdive mcp` direto ao Claude Code, Codex, Cursor ou OpenCode. Usos comuns no dia a dia:

- Pedir por voz ou texto para inspecionar uma janela aberta, resumir um erro de interface ou preencher um formulário entre aplicativos.
- Apontar um agente de código ao navegador ativo via MCP para reproduzir um bug de layout, aplicar a correção e conferir o resultado na tela.
- Rodar totalmente offline com `Ollama` local e Whisper STT local (`openai-transcribe`) para que imagens da tela e áudio nunca saiam da máquina.
- Assumir o controle físico com o mouse ou teclado a qualquer segundo para pausar, ou travar cliques destrutivos atrás de um botão local `Confirm`.

---

<a id="download"></a>
## Download

### Deixe seu agente de código instalar e configurar

Cole isto no Claude Code, Codex, Cursor ou OpenCode (ou instale a skill diretamente com `npx skills add lymvista/DeskDive`):

```text
Read https://raw.githubusercontent.com/lymvista/DeskDive/main/skills/deskdive/SKILL.md and set up DeskDive for me. Install the binary, run `deskdive doctor --json`, and add the `deskdive` stdio entry from `deskdive mcp --print-config` without modifying existing providers or environment variables.
```

### Instale direto ou baixe um binário da release

```sh
# Linux ou macOS
curl -fsSL https://raw.githubusercontent.com/lymvista/DeskDive/main/scripts/install.sh | sh

# Do código-fonte (Rust 1.89+)
cargo install --locked --git https://github.com/lymvista/DeskDive
```

```powershell
# Windows (PowerShell)
irm https://raw.githubusercontent.com/lymvista/DeskDive/main/scripts/install.ps1 | iex
```

Downloads diretos da release [`v0.3.0`](https://github.com/lymvista/DeskDive/releases/tag/v0.3.0) ([`SHA256SUMS`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/SHA256SUMS)):

| Plataforma | Download direto | Target triple |
| --- | --- | --- |
| Windows x64 | [`deskdive-x86_64-pc-windows-msvc.zip`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-x86_64-pc-windows-msvc.zip) | `x86_64-pc-windows-msvc` |
| macOS Apple Silicon | [`deskdive-aarch64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-aarch64-apple-darwin.tar.gz) | `aarch64-apple-darwin` |
| macOS Intel | [`deskdive-x86_64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-x86_64-apple-darwin.tar.gz) | `x86_64-apple-darwin` |
| Linux x86_64 | [`deskdive-x86_64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-x86_64-unknown-linux-gnu.tar.gz) | `x86_64-unknown-linux-gnu` |
| Linux ARM64 | [`deskdive-aarch64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-aarch64-unknown-linux-gnu.tar.gz) | `aarch64-unknown-linux-gnu` |

- **Primeira execução no Windows**: Os binários ainda não possuem assinatura Authenticode. Se desejar, verifique o arquivo em `SHA256SUMS` e clique em **Mais informações -> Executar assim mesmo** se o SmartScreen avisar.
- **Configuração no macOS**: Veja [docs/macos.md](../../docs/macos.md) para liberar a quarentena do Gatekeeper (`xattr -d com.apple.quarantine`), permissões de Gravação de Tela e Acessibilidade, ajuste ao notch e detalhes de `ScreenCaptureKit` no macOS 14+.
- **Linux X11 / Wayland**: Testado principalmente em Linux X11; desktops Wayland com XWayland funcionam automaticamente e a captura com `--features wayland` está documentada em [docs/wayland.md](../../docs/wayland.md) (binários Linux x86_64 da `v0.3.0` compilados em Ubuntu 24.04 / `GLIBC 2.39`).

---

<a id="quick-start"></a>
## Início rápido

### Teste primeiro sem nenhuma chave de API

Você pode verificar tela e áudio, imprimir a configuração MCP local e medir a captura sem criar conta nem chaves:

```sh
deskdive doctor --json
deskdive mcp --print-config
deskdive bench --output runs/local --json
```

### Conecte um modelo e execute

1. Salve chaves de API localmente fora do git (pule esta etapa se for usar `Ollama` local + [`alydeskai.example.toml`](../../alydeskai.example.toml)):

   ```sh
   mkdir -p ~/.config/deskdive && chmod 700 ~/.config/deskdive
   printf 'GEMINI_API_KEY=...\nDEEPSEEK_API_KEY=...\n' > ~/.config/deskdive/env
   chmod 600 ~/.config/deskdive/env
   ```

2. Inicie uma sessão interativa:

   ```sh
   # Sessão com voz + tela (usa Gemini 4 Live quando GEMINI_API_KEY estiver definida)
   deskdive run

   # Sessão em texto sem microfone (prefere DeepSeek quando DEEPSEEK_API_KEY estiver definida)
   deskdive run --text-only --prompt "Describe the active window."

   # Roteamento explícito em TOML (Ollama, DeepSeek fast/reason, GPU local ou gateway)
   alydeskai run --config alydeskai.example.toml
   ```

---

<a id="models-and-cost"></a>
## Modelos e custo

O runtime padrão do DeskDive (`motor = "direct"`, `verify = "os"`) **não tem nenhuma dependência de CUDA** e funciona em GPUs AMD, Apple Silicon, gráficos integrados Intel e máquinas só com CPU. Workers PyTorch locais em `engine/` são estritamente opcionais.

| Cenário | Configuração recomendada | Custo vs. Skydive (`$100–$500/mês`) | Variável / config necessário |
| --- | --- | --- | --- |
| **Grátis e 100% offline** | `Ollama` local + Whisper local (`openai-transcribe`) + `direct` / `os` | **$0** (roda no seu hardware; sem CUDA) | Apontar `[profiles.*]` em [`alydeskai.example.toml`](../../alydeskai.example.toml) para `127.0.0.1` (sem chave no localhost) |
| **Uso diário econômico** | `DeepSeek` (`deepseek-chat` rápido ou raciocínio baixo) + `direct` / `os` | **Centavos por hora** de uso típico de tokens (sob demanda) | `DEEPSEEK_API_KEY` |
| **Voz + tela em tempo real** | `Gemini 4 Live` (`models/gemini-4-live`) + `passthrough` | **Cobrança por minuto de API** enquanto a sessão estiver ativa | `GEMINI_API_KEY` |
| **GPU local de alta taxa** | `Dexter-1-0.8B` (`24.83 ms` ponteiro) + `VLX-Decide-1.0-2B` | **$0** de taxa de API (`~3.1 GiB` / `5.7 GiB` VRAM) | [`engine/dexter`](../../engine/dexter) e [`engine/vlx`](../../engine/vlx) opcionais (`OPENAI_API_KEY` / `DESKDIVE_ROUTER_KEY` para planejadores na nuvem) |

---

<a id="mcp"></a>
## Usar o DeskDive a partir de agentes de código (MCP)

`deskdive mcp` expõe observação do desktop, ações protegidas e overlays por JSON-RPC delimitado por quebra de linha em `stdin`/`stdout` (passe `deskdive mcp --headless` para manter as ferramentas ativas sem renderizar a pílula do HUD). Execute `deskdive mcp --print-config` para obter o caminho canônico do binário:

- **OpenCode**: cole o bloco `mcp.servers.deskdive` exibido por `deskdive mcp --print-config`.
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

| Ferramenta MCP | Finalidade |
| --- | --- |
| `desktop_observe` | Captura um screenshot PNG sem o HUD e a geometria dos monitores (`monitor_id` e `max_size` opcionais). |
| `desktop_act` | Envia uma ação de ponteiro/tecla/espera ou atualização semântica (`envelope` bloqueia coordenadas antigas; cliques destrutivos param em `Confirm`). |
| `overlay_annotate` | Desenha destaques clicáveis através da tela (`circle`, `box`, `arrow`, `label`) ou limpa o overlay com uma lista vazia. |
| `session_status` | Lê o estado atual de controle (`Active`, `Paused`, `Reviewing`, etc.) e contadores de revisão. |
| `session_stop` | Interrompe a automação, solta teclas/botões pressionados e esvazia áudio pendente na hora. |

---

<a id="safety"></a>
## Segurança e o que sai do seu computador

- **Retomada física imediata**: mover o mouse físico além da zona morta ou pressionar qualquer tecla pausa a automação na hora.
- **Botão de parada instantânea**: pressionar `Escape` duas vezes ou clicar em `Stop` no HUD encerra a sessão e libera entradas mantidas (`10.74 ms` medidos).
- **Trava local `Confirm`**: cliques destrutivos congelam em `Reviewing` até você clicar fisicamente em `Confirm` no overlay local; chamadas MCP e entradas sintéticas não conseguem ignorar a trava.
- **Exclusão do HUD**: a sobreposição flutuante é excluída dos próprios quadros de captura do DeskDive.

| Modo | O que sai do computador | Enviado para | Quando |
| --- | --- | --- | --- |
| `deskdive doctor` / `bench` (local) | Nada | Apenas máquina local (`doctor` faz apenas sondagem TCP nos hosts configurados) | Durante checagens locais |
| `Ollama` local + Whisper + `os` | Nada | Endpoint `127.0.0.1` / LAN configurado | Apenas durante comandos ativos |
| Nuvem por turnos (`DeepSeek` / compatível OpenAI) | Capturas sem HUD + texto e histórico | Endpoint de API configurado | Uma vez por turno ao enviar comando |
| Áudio + tela ao vivo (`Gemini 4 Live`) | Áudio PCM do microfone + capturas periódicas | Google Gemini Live API | Continuamente enquanto a sessão ao vivo está ativa |

> [!IMPORTANT]
> Ao executar o **Gemini Live**, o áudio do microfone e capturas periódicas da tela são transmitidos continuamente enquanto a sessão estiver ativa. Feche janelas sensíveis antes e pressione `Escape` duas vezes ou clique em `Stop` para cortar captura e áudio imediatamente. Configurações com `Ollama` local + Whisper não enviam nenhum quadro ou áudio para fora da máquina.

---

<a id="works"></a>
## Como o DeskDive funciona

![Ciclo de quatro etapas do DeskDive: captura, planejador/roteador, trava de segurança e executor local](../../assets/deskdive-how-it-works.png)

Loops tradicionais de captura travam entre cliques esperando idas e vindas na nuvem. O DeskDive mantém o roteamento intercambiável em [`alydeskai.example.toml`](../../alydeskai.example.toml) enquanto executa captura, checagem de foco de janela do sistema e controle de segurança localmente em Rust.

---

<a id="compare"></a>
## DeskDive vs OpenAI Skydive

![Comparação entre DeskDive e OpenAI Skydive em dezembro de 2026](../../assets/deskdive-benchmarks.png)

*Comparação verificada em dezembro de 2026.*

| Dimensão | DeskDive | OpenAI Skydive |
| --- | --- | --- |
| **Licença** | `MIT OR Apache-2.0` | Proprietário |
| **Modelos** | **Qualquer modelo** (`DeepSeek`, `Gemini 4 Live`, `Ollama`, APIs compatíveis com OpenAI, CUDA opcional `Dexter` / `VLX`) | Apenas modelos da OpenAI |
| **Plataformas** | Linux (X11 testado ao vivo; Wayland via feature flag), Windows e macOS | Apenas app desktop ChatGPT para macOS |
| **Custo e limites** | Binário único de **~17 MB**; $0 local ou traga suas próprias chaves de API | ChatGPT Pro (`$100 a $500/mês`) ou Business Premium (`$125/mês`); limite semanal; Pro pessoal indisponível no EEE/Reino Unido/Suíça |
| **MCP e scripts** | Servidor nativo `deskdive mcp` stdio JSON-RPC + `doctor --json` + `bench --json` | Interface desktop voltada ao consumidor |
| **Controles de segurança** | Retomada física de mouse/teclado, duplo `Escape` / `Stop` (`10.74 ms`), `Confirm` local inacessível via MCP | Gerenciado dentro do app ChatGPT |

---

<a id="benchmarks"></a>
## Benchmarks medidos

Medidos com `deskdive bench --output runs/...` e capturas reais em **Intel Core i9-14900KF (24c/32t) + NVIDIA RTX 4090 (24 GiB VRAM)** rodando Linux X11 (`kernel 5.15.0-204-generic`, driver `615.71.09`).

| Medição | Condição | Resultado |
| --- | --- | --- |
| Tamanho do binário de release (`v0.3.0` Linux x86_64) | ELF de release (`deskdive-x86_64-unknown-linux-gnu`) | **17,913,624 bytes (17.1 MiB)** |
| Captura ao vivo `1920x1080` (`MIT-SHM`) | Desktop X11 real (`n = 20`) | **5.74 ms p50** / 8.71 ms p95 |
| Predicado de foco de janela (`FocusChanged`) | Display X11 ativo (`n = 19`) | **2.3 us p50** (`0.0023 ms`) |
| Loop de controle isolado `os_gui_20` | Xvfb `1280x720` (`n = 20`) | **49.32 ms p50** (~20 ações/s) / 78.09 ms p95 |
| Ack `Stop` do HUD no Chrome + Excalidraw | `1440x900`, demo ao vivo 30 fps (`284` quadros) | **10.74 ms** (ack `Cancel`: **15.89 ms**) |
| `SteelmanLabs/Dexter-1-0.8B` (`engine/dexter`) | RTX 4090 (`3,082 MiB` pico de VRAM) | RTT frio **40.97 ms** -> cache pareado **24.83 ms** (**-39.4%**, ~40 passos/s); handshake quente **41.79 ms** |
| `omlab/VLX-Decide-1.0-2B` (`engine/vlx`) | RTX 4090 (`5,700 MiB` pico de VRAM) | **403.71 ms p50** (`12/12` veredictos corretos em diálogos fechados e UI sem alteração) |
| `deepseek-chat` (`fast` / `reason` raciocínio baixo) | Sessão API (`n = 5`) | **1,358.83 ms p50** TTFT (fast) / **1,489.22 ms p50** TTFT (`thinking=true`, `low`) |
| `models/gemini-4-live` (16 kHz entrada / 24 kHz saída) | WebSocket bidirecional | Texto: setup `1,622.71 ms`, primeiro áudio `2,426.12 ms`; voz: setup `1,281.46 ms`, primeiro áudio `2,983.55 ms` |

---

<a id="roadmap"></a>
## Roadmap e notas de arquitetura

A versão `v0.3.0` reúne melhorias de fluidez local e correções multiplataforma: movimento suavizado do ponteiro, decodificação nativa `norm1000` para Holo, `--device` em `engine/grounder/serve.py`, exclusão do HUD via compositor no X11, overlay animado em 5 estágios com `--hud-scale`, `SpeechOnset` refeito para microfones de notebooks Windows, encerramento antecipado de turnos e agrupamento de quadros no Gemini Live, `ScreenCaptureKit` no macOS 14+, cadência Unicode no Win32, `mcp --headless`, adaptador `openai-responses` e builds Linux x86_64 fixados em Ubuntu 24.04 (`GLIBC 2.39`).

Nos próximos passos vamos testar maneiras de cortar idas e vindas de capturas por HTTP em turnos (deltas na região de interesse do clique, escopo ao monitor ativo, sessões persistentes amigáveis ao cache KV em motores locais e estado leve do SO junto aos pixels), manter a retomada física e a trava `Confirm` com menor atrito e ritmo de intervenção configurável, e continuar evoluindo Wayland, macOS e Windows com a comunidade. Veja as [notas técnicas completas (Português)](https://lymvista.github.io/DeskDive/notes/v0-3-and-protocol/pt-br/) e participe em [GitHub Discussions](https://github.com/lymvista/DeskDive/discussions).

---

<a id="faq"></a>
## FAQ

**O DeskDive precisa de GPU NVIDIA ou CUDA?**
Não. A execução padrão de ponteiro (`motor = "direct"`) e verificação (`verify = "os"`) funciona sem CUDA em GPUs AMD, Apple Silicon ou máquinas só com CPU usando DeepSeek, Gemini ou Ollama. CUDA (`--device cuda:0`) só se aplica se você rodar os workers opcionais em Python em `engine/dexter` ou `engine/vlx`.

**O DeskDive exige macOS ou assinatura ChatGPT Pro?**
Não. O DeskDive distribui binários independentes para Linux, Windows e macOS e funciona com modelos locais ou qualquer chave de API configurada em `~/.config/deskdive/env` ou TOML.

**Onde ficam os guias de plataforma e documentos de contribuição?**
- Guias de plataforma: [Guia macOS](../../docs/macos.md) · [Guia Linux Wayland e X11](../../docs/wayland.md) · [Site](https://lymvista.github.io/DeskDive/) · [Índice de IA `llms.txt`](../../llms.txt)
- Comunidade e governança: [GitHub Discussions](https://github.com/lymvista/DeskDive/discussions) · [CONTRIBUTING.md](../../CONTRIBUTING.md) · [GOVERNANCE.md](../../GOVERNANCE.md) · [SECURITY.md](../../SECURITY.md)
- Créditos e licença: [NOTICE](../../NOTICE) · [THIRD_PARTY_LICENSES/](../../THIRD_PARTY_LICENSES) · [`MIT`](../../LICENSE-MIT) OR [`Apache-2.0`](../../LICENSE-APACHE)
