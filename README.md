<p align="center">
  <img src="docs/brand/rehear-app-icon-256.png" width="128" height="128" alt="Ícone do rehear.">
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/brand/rehear-logo-horizontal-off-white.svg">
    <img src="docs/brand/rehear-logo-horizontal-preto.svg" width="280" alt="rehear.">
  </picture>
</p>

<p align="center"><strong>Hear what just happened.</strong></p>

<p align="center">
  Português · <a href="README.en.md">English</a>
</p>

---

O **rehear.** dá ao seu PC uma memória curta para o som. Ele fica na área de notificação
da barra de tarefas, guardando os últimos minutos do áudio do sistema e do microfone.
Quando algo merece ficar, um clique ou um atalho salva o que acabou de acontecer: os
últimos 30 segundos, 1 minuto, 5 minutos ou tudo o que está no buffer. O que não for
salvo expira.

Esta é a versão para **Windows 10 22H2 e Windows 11** (x64 e ARM64), escrita em Rust. Ela
segue o comportamento e a arquitetura da [versão para Mac](https://github.com/gaia-j/rehear-mac).

- **Retroativo:** você decide o que guardar depois de ouvir.
- **Duas fontes, em sincronia:** sistema e microfone em faixas separadas, alinhadas pelo
  mesmo relógio (QPC). Exporta mixado, separado ou ambos, em M4A ou WAV.
- **Discreto:** só um ícone na bandeja, sem janela principal e sem botão na barra de
  tarefas. Poucos despertares por segundo e nenhuma interface carregada enquanto só a
  bandeja está ativa.
- **Privado:** tudo local. Sem rede, sem conta, sem telemetria.
- **Nativo:** WASAPI (loopback de processo ou de endpoint) e Media Foundation (AAC e M4A).
  Sem Electron, sem FFmpeg, sem driver virtual.

## Sumário

- [Requisitos](#requisitos)
- [Compilar](#compilar)
- [Instalar](#instalar)
- [Assinatura de código](#assinatura-de-código)
- [Permissões](#permissões)
- [Uso](#uso)
- [Arquitetura](#arquitetura)
- [Testes](#testes)
- [Estrutura do projeto](#estrutura-do-projeto)
- [Dependências](#dependências)
- [Estado da validação e limitações](#estado-da-validação-e-limitações)

## Requisitos

- Windows 10 22H2 ou Windows 11, x64 ou ARM64.
- Para compilar:
  - Rust estável (1.80 ou mais recente), instalado com o `rustup`;
  - Visual Studio 2022 Build Tools com a carga "Desenvolvimento para desktop com C++"
    (MSVC e Windows SDK). O SDK fornece o `rc.exe`, usado para os ícones e o manifesto.
  - Para ARM64: o componente "MSVC ARM64 build tools" e `rustup target add aarch64-pc-windows-msvc`.
- Edições **N** do Windows precisam do *Media Feature Pack* (o codificador AAC vem dele).

## Compilar

```powershell
git clone <este repositório> rehear-win
cd rehear-win
cargo test --workspace                      # núcleo + testes do Media Foundation
cargo build --release -p rehear-windows     # target\release\rehear.exe
```

Para gerar os dois executáveis (x64 e ARM64), com assinatura opcional:

```powershell
.\scripts\build-release.ps1
.\scripts\build-release.ps1 -CertThumbprint <impressão digital do certificado>
```

O resultado fica em `dist\rehear-<versão>-x64\` e `dist\rehear-<versão>-arm64\`.

O núcleo (`rehear-core`) não depende do Windows: `cargo test -p rehear-core` roda em
qualquer sistema, sem hardware de áudio.

O `build-release.ps1` liga o runtime do C estaticamente (`RUSTFLAGS=-C target-feature=+crt-static`),
então o `rehear.exe` de release roda sem o Visual C++ Redistributable. Para ter isso em todo
`cargo build`, crie `.cargo/config.toml` com:

```toml
[target.'cfg(all(windows, target_env = "msvc"))']
rustflags = ["-C", "target-feature=+crt-static"]
```

O workflow de CI do GitHub Actions está em `docs/ci/github-actions-ci.yml`. Para ativá-lo,
copie para `.github/workflows/ci.yml`.

## Instalar

O `rehear.exe` é um único arquivo, sem instalador:

1. Copie para uma pasta fixa, por exemplo `%LOCALAPPDATA%\Programs\rehear\rehear.exe`.
2. Abra. O ícone aparece na área de notificação (talvez dentro do menu `^` de ícones
   ocultos; arraste-o para a barra se quiser vê-lo sempre).
3. Em **Ajustes… › Geral**, marque **Iniciar com o Windows**. Isso cria o valor `rehear` em
   `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`. Se você mover o executável, marque
   de novo.

Para desinstalar: desmarque "Iniciar com o Windows", saia pelo menu e apague o executável,
`%APPDATA%\rehear` (ajustes) e `%LOCALAPPDATA%\rehear` (temporários e log).

## Assinatura de código

Executáveis sem assinatura baixados da internet disparam o aviso do **SmartScreen**
("O Windows protegeu o computador"). Para distribuir:

- Assine com um certificado de assinatura de código (OV ou EV) usando o `signtool`, do
  Windows SDK, sempre com carimbo de tempo:

  ```powershell
  signtool sign /sha1 <impressão digital> /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 rehear.exe
  ```

  O `scripts\build-release.ps1 -CertThumbprint ...` já faz isso.
- Certificados **EV** ganham reputação no SmartScreen imediatamente. Com **OV**, o aviso
  diminui conforme o arquivo é baixado por mais pessoas.
- Uma alternativa sem certificado próprio é o **Azure Trusted Signing**.
- Para uso pessoal, um executável compilado na própria máquina não recebe a marca da
  internet e não dispara o SmartScreen.

## Permissões

- **Microfone:** o Windows pode bloquear o acesso de apps da área de trabalho em
  *Configurações › Privacidade e segurança › Microfone*. São três chaves:
  - "Acesso ao microfone" (para o dispositivo);
  - "Permitir que os aplicativos acessem o microfone";
  - "Permitir que aplicativos da área de trabalho acessem o microfone".

  O rehear. lê essas três chaves no registro (`CapabilityAccessManager\ConsentStore\microphone`)
  e também trata `E_ACCESSDENIED` ao abrir o dispositivo. Quando o acesso está bloqueado,
  o menu e os Ajustes mostram "Bloqueado pela privacidade do Windows" e um atalho para
  `ms-settings:privacy-microphone`.
- **Áudio do sistema:** não precisa de permissão. O loopback do WASAPI captura o que toca
  na saída.
- **Atalhos globais:** usam `RegisterHotKey`, que não precisa de permissão nem de gancho de
  teclado.

## Uso

Clique (esquerdo ou direito) no ícone para abrir o menu:

- estado e nível de cada fonte e duração disponível;
- **Salvar últimos 30 s / último 1 min / últimos 5 min / tudo**;
- **Formato** (M4A ou WAV) e **Conteúdo** (mixado, fontes separadas ou ambos);
- **Pausar / Retomar captura**;
- **Ajustes…**, **Abrir pasta de gravações** e **Sair**.

O ícone muda conforme o estado: Sound Recall (gravando), pausa, alerta (erro ou microfone
bloqueado), seta para baixo (salvando) e visto (salvo). A versão clara ou escura acompanha
o tema da barra de tarefas. O tooltip mostra, por exemplo, "rehear. — 4:32 disponíveis".

Atalhos globais padrão (configuráveis em **Ajustes › Atalhos**):

| Ação | Atalho |
|---|---|
| Salvar últimos 30 s | Ctrl+Alt+Shift+1 |
| Salvar último 1 min | Ctrl+Alt+Shift+2 |
| Salvar últimos 5 min | Ctrl+Alt+Shift+3 |
| Salvar todo o buffer | Ctrl+Alt+Shift+0 |
| Pausar / retomar | (sem atalho) |

Ctrl+Alt sozinho não é usado porque equivale ao AltGr em vários layouts (incluindo o
ABNT2). Se outro app já usa uma combinação, o rehear. mostra "em uso" no menu e nos Ajustes.

Os arquivos vão para `%USERPROFILE%\Music\rehear` (configurável), com nomes iguais aos do
Mac: `rehear 2026-12-04 11-23-45 - Mix.m4a`, `... - Sistema.m4a`, `... - Microfone.m4a`.
Depois de um salvamento bem-sucedido, o áudio salvo sai do buffer, exceto os últimos 3 s.
Assim o próximo salvamento não repete o anterior, mas também não começa num corte seco.

### Ajustes

| Aba | Conteúdo |
|---|---|
| Geral | Duração do buffer (30 s a 60 min), armazenamento (automático: RAM até 10 min; memória; disco), captura ativada, iniciar com o Windows, uso atual, limpar buffer |
| Áudio | Sistema e microfone (liga/desliga, estado, nível), escolha do microfone ("Padrão do sistema" acompanha o padrão do Windows), volume de exportação por fonte (0–200%), atalho para a privacidade do microfone |
| Exportação | Formato, conteúdo, pasta, mostrar no Explorador depois de salvar |
| Atalhos | Campos de atalho do Windows, avisos de conflito, restaurar padrões |
| Sobre | Ícone, nome, slogan, versão |

Os ajustes ficam em `%APPDATA%\rehear\settings.ini` (texto `chave=valor`).

## Arquitetura

```
thread de captura (MMCSS "Pro Audio")  →  ring buffer SPSC lock-free  →  thread de processamento
  WASAPI, polling a cada 100 ms,           cabeçalho com o QPC de           (timer "waitable" de 1 s,
  só copia amostras                        cada bloco                        tolerância de 300 ms)
                                                                             → resample para 48 kHz (se preciso)
                                                                             → correção de drift
                                                                             → AAC contínuo (Media Foundation)
                                                                             → segmentos de ~10 s (RAM ou disco)
                                                                             → expiração
exportação (thread própria) → snapshots imutáveis → decodifica sob demanda → mix + limitador → WAV / M4A
```

O workspace tem duas crates:

- **`rehear-core`**: tudo que não depende do sistema operacional, com testes que rodam em
  qualquer máquina. O codec fica atrás de um *trait* (`codec::Codec`), pronto para um futuro
  `rehear-linux` com PipeWire e Opus.
- **`rehear-windows`**: captura WASAPI, codec e M4A do Media Foundation, bandeja, menu,
  Ajustes, atalhos, inicialização automática e eventos do sistema.

| Mac | Windows |
|---|---|
| Core Audio Process Tap | **Loopback de processo** do WASAPI (`ActivateAudioInterfaceAsync` com `PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE`): tudo exceto o próprio rehear. Disponível a partir do Windows 10 build 20348 e no Windows 11. No Windows 10 22H2, cai automaticamente para o loopback do endpoint de saída padrão |
| AVAudioEngine | WASAPI compartilhado, com seleção de dispositivo |
| `mach_absolute_time` | `pu64QPCPosition` do `IAudioCaptureClient::GetBuffer` (QPC em unidades de 100 ns) |
| ARRingBuffer.c | `rehear_core::ring`: mesmo layout de registro, em Rust, com metades produtor/consumidor separadas no tipo |
| AVAudioConverter (resample) | Pede 48 kHz ao WASAPI (`AUTOCONVERTPCM`). Se o dispositivo recusar, usa o formato do mixer e o `rehear_core::resampler` (sinc com janela de Kaiser, sem atraso de tempo) |
| AVAudioConverter (AAC) | MFTs AAC do Media Foundation, em pacotes crus de 1024 quadros |
| AVAudioFile | `IMFSinkWriter` (M4A) e escritor WAV próprio (PCM 24 bits, `WAVE_FORMAT_EXTENSIBLE`) |
| Notificações do Core Audio | `IMMNotificationClient` e `AUDCLNT_E_DEVICE_INVALIDATED` (novo run) |
| NSWorkspace sleep/wake | `WM_POWERBROADCAST` (`PBT_APMSUSPEND` / `PBT_APMRESUMEAUTOMATIC`) |
| Carbon `RegisterEventHotKey` | `RegisterHotKey` |
| SMAppService | `HKCU\...\Run` |
| SwiftUI MenuBarExtra | `Shell_NotifyIconW` (versão 4) e menu Win32 |

Princípios mantidos da versão para Mac:

- **Nada bloqueia a thread de áudio:** sem alocação, lock, disco ou codificação. Se o ring
  enche, o bloco é descartado e contado.
- **Modelo de tempo:** dentro de um run, a amostra `k` está em `âncora + k/48000` no QPC.
- **Correção de drift idêntica:**
  - média móvel exponencial do erro (α = 0,05);
  - 1 amostra duplicada ou descartada por bloco acima de 0,5 ms;
  - lacunas acima de 50 ms viram silêncio, ou descarte da sobreposição;
  - acima de 5 s, começa um novo run.

  Uma diferença: uma sobreposição maior que um bloco é descartada **inteira**. No Mac, o
  resíduo abaixo de 50 ms ficava para a correção lenta, de 1 amostra por bloco, o que
  levava dezenas de segundos. Há um teste para isso.
- **Loopback silencioso:** o WASAPI não entrega pacotes enquanto nada toca. A thread de
  captura grava registros de silêncio sem amostras até ~100 ms antes de "agora". Quando o
  som volta, ela preenche a lacuna exata, então o buffer cobre o tempo real sem novos runs.
- **AAC contínuo por run:** a latência encoder + decoder é medida com um impulso na
  inicialização. A decodificação a partir do meio do buffer usa 3 pacotes de pré-roll.
- **Exportação sem parar a captura:** os segmentos são `Arc` imutáveis. Um arquivo de
  segmento que expira durante uma exportação só é apagado quando a última referência
  some.
- **Limitador:** ataque instantâneo, release de 150 ms, teto de −1 dBFS e *clamp*.
- **Limpeza:** cada execução usa `%LOCALAPPDATA%\rehear\Sessions\<uuid>`. Sessões antigas
  são apagadas ao iniciar, e a atual ao sair (inclusive no logoff, via `WM_ENDSESSION`).

### Consumo de CPU, RAM e energia

- As threads de captura acordam ~10 vezes por segundo (buffer WASAPI de 1 s), em vez das
  100 vezes de um stream orientado a eventos de 10 ms.
- O processamento roda em lote: uma vez por segundo, num timer *waitable* com tolerância
  que o Windows pode agrupar com outros despertares.
- O tooltip atualiza a cada 1 s enquanto o buffer enche e a cada 5 s depois
  (`SetCoalescableTimer`).
- Medidores de nível e atualização a 4 Hz só enquanto o menu ou os Ajustes estão abertos.
- A janela de Ajustes só existe enquanto está aberta. Parado, ficam a janela oculta, o
  ícone e as threads.
- Buffer de 5 min em RAM: cerca de 10 MB de AAC (192 + 96 kbps), mais o executável.

### Interface: por que Win32 puro

Bandeja e menu são Win32. Os Ajustes também: Common Controls v6 (abas, trackbars, campo de
atalho, barras de progresso), DPI por monitor (v2), fonte do sistema. Motivos:

- nenhuma dependência e nenhum runtime extra;
- aparência nativa no Windows 10 e 11;
- a janela é criada sob demanda e destruída ao fechar, então custa zero enquanto só a
  bandeja está ativa;
- o campo de atalho (`msctls_hotkey32`) é o controle padrão do Windows para isso.

Frameworks multiplataforma (egui, Slint, iced, GTK) trariam vários MB e um runtime gráfico
para uma janela que quase nunca abre. A versão para Linux vai precisar da sua própria
integração com a bandeja ou indicador de qualquer forma. O que é compartilhável já está no
`rehear-core`.

## Testes

```powershell
cargo test --workspace
```

**`rehear-core`** (47 testes, rodam em qualquer sistema e usam um codec de teste sem perdas
que exige pré-roll):

| Arquivo | O que cobre |
|---|---|
| `ring_buffer.rs` | Ida e volta, mapeamento de canais, overflow contado, *wrap-around*, registro grande demais, silêncio sem amostras, concorrência produtor/consumidor |
| `rolling_buffer.rs` | Latência do codec, segmentos de 10 s contíguos, expiração, redução do buffer, modo disco, segmento preso por exportação, modo automático, limpeza de sessões, overflow não fatal, silêncio do loopback, novo run após 8 s |
| `sync.rs` | Taxas e inícios diferentes (44,1 e 48 kHz), drift de −250 / +400 ppm, drift com resample, lacuna de 700 ms, sobreposição de 300 ms, regras do corretor, precisão do resampler |
| `export.rs` | Duração e formato, layout de canais, "ambos" com 3 arquivos, mix sem clipping, ganho, fonte única, buffer vazio, continuidade entre segmentos, exportação concorrente à captura, nomes únicos sem temporários, limitador |
| `discard_after_save.rs` | Sobram só 3 s depois de salvar, próximo salvamento começa 3 s antes, alinhamento da sobreposição, salvar duas vezes, piso de descarte |
| `settings.rs` | Ida e volta do arquivo de ajustes, valores inválidos, formatação |

**`rehear-windows`** (só no Windows, sem dispositivo de áudio):

- medição da latência do AAC do Media Foundation;
- encoder e decoder (1 pacote por 1024 quadros, nível RMS);
- pipeline completo com AAC real: cliques alinhados em ±1 ms entre fontes;
- M4A decodificado de volta com a duração certa.

## Estrutura do projeto

```
Cargo.toml                      workspace
docs/ci/github-actions-ci.yml   CI (copiar para .github/workflows/)
crates/rehear-core/
  src/ring.rs                   ring buffer SPSC lock-free
  src/clock.rs                  relógio comum (QPC / ns)
  src/drift.rs                  correção de drift e lacunas
  src/resampler.rs              resampler sinc
  src/codec.rs                  trait do codec, medição de latência, codec de teste
  src/segment.rs                segmentos e armazenamento RAM/disco
  src/pipeline.rs               ring → 48 kHz → drift → codec → segmentos → expiração
  src/timeline.rs               decodificação sob demanda com pré-roll
  src/export.rs, limiter.rs     janela, mix, ganho, limitador, arquivos
  src/wav.rs                    WAV 24 bits
  src/session.rs                pastas temporárias
  src/settings.rs, format.rs    ajustes e textos
  tests/                        testes de integração
crates/rehear-windows/
  src/capture.rs                WASAPI (loopback de processo / endpoint, microfone)
  src/mf.rs                     AAC e M4A do Media Foundation (+ testes)
  src/controller.rs             orquestração, threads, dispositivos, suspensão
  src/devices.rs                IMMDeviceEnumerator, notificações, privacidade
  src/app.rs                    janela oculta, menu, ações, energia, tema
  src/tray.rs                   Shell_NotifyIconW
  src/settings_window.rs        Ajustes
  src/hotkeys.rs, autostart.rs  RegisterHotKey, chave Run
  resources/                    .ico, manifesto, .rc
docs/brand/                     ícone, logos, Sound Recall (SVG) e ícones da bandeja (SVG)
scripts/build-release.ps1       build x64 + ARM64 e assinatura
```

## Dependências

| Crate | Por quê |
|---|---|
| [`windows`](https://crates.io/crates/windows) e `windows-core` (Microsoft) | Bindings oficiais das APIs do Windows. São a única dependência de execução |
| [`embed-resource`](https://crates.io/crates/embed-resource) (só no build) | Compila o `.rc` (ícones, manifesto, versão) com o `rc.exe` do SDK. O Cargo não tem como ligar recursos sozinho |

O `rehear-core` não tem dependências: UUID, WAV, resampler e o arquivo de ajustes usam só a
biblioteca padrão.

## Estado da validação e limitações

- `rehear-core`: os 47 testes passam (Linux).
- `rehear-windows`: passa no *type-check* do compilador para `x86_64-pc-windows-msvc` e
  `aarch64-pc-windows-msvc`. As assinaturas das APIs foram conferidas no `windows` 0.62.2.
  **Falta rodar num PC com Windows:** `cargo test --workspace` (testes do Media Foundation)
  e um teste manual com áudio real. Pontos a observar nesse teste:
  - se o loopback de processo inicia no Windows 11 (no Windows 10 22H2 o esperado é o
    fallback, registrado no log);
  - como o bloqueio do microfone aparece (erro na ativação ou silêncio). A detecção cobre
    os dois casos: registro e `E_ACCESSDENIED`;
  - se cada amostra de saída do encoder AAC é exatamente um pacote (o teste
    `encoder_emits_one_packet_per_1024_frames...` verifica).
- Os SVGs do Sound Recall citados como referência (`docs/brand/rehear-sound-recall-*.svg`)
  não existem no repositório do Mac. Foram redesenhados a partir do ícone de 36 px da barra
  de menus.
- No *Modern Standby*, o Windows nem sempre envia `PBT_APMSUSPEND`. Nesse caso, a lacuna de
  tempo na volta abre um novo run, e o buffer continua válido.
- Áudio multicanal (5.1/7.1) só acontece no fallback sem `AUTOCONVERTPCM`. Nesse caso, a
  captura usa os canais frontais esquerdo e direito.
- O log de diagnóstico fica em `%LOCALAPPDATA%\rehear\rehear.log` (no máximo 1 MB, só
  local).
