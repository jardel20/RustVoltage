# RustVoltage — plano de projeto

Equivalente em Rust/Slint ao **Lenovo Vantage** para Linux (interpretei "Voltage" como Vantage; o Vantage não existe para Linux, então este app ocupa esse espaço).
Máquina de desenvolvimento: **Yoga Slim 7 14IMH9 (83GM)**, NixOS, driver `ideapad_acpi` carregado.

## 1. O que a máquina expõe (verificado)

| Recurso | Interface | Estado atual | Escrita |
|---|---|---|---|
| Modo de conservação da bateria (limite ~80%) | `/sys/bus/platform/drivers/ideapad_acpi/VPC2004:00/conservation_mode` | 1 | root |
| Modo de carga (`Fast`/`Standard`/`Long_Life`) | `/sys/class/power_supply/BAT0/charge_types` | Long_Life | root |
| Perfil de energia | `platform_profile` (`low-power`/`balanced`/`performance`) e `power-profiles-daemon` (ativo) | balanced | PPD via D-Bus, sem root |
| Fn Lock | `.../VPC2004:00/fn_lock` + LED `platform::fnlock` | 0 | root |
| Modo do ventilador | `.../fan_mode` | 1 | root |
| Energia da câmera | `.../camera_power` | 1 | root |
| Carregamento USB com notebook desligado | `.../usb_charging` | 1 | root |
| Backlight do teclado | LED `platform::kbd_backlight` | — | logind (sem root) |
| LED do mic mute | LED `platform::micmute` | — | — |
| Brilho da tela | `/sys/class/backlight/intel_backlight` | — | logind (sem root) |
| Bateria (ciclos, energia cheia/projeto, tensão, potência, serial) | `/sys/class/power_supply/BAT0/*` + UPower | leitura | — |
| Temperaturas | `hwmon` (coretemp, nvme, thermal zones) | leitura | — |
| CPU: EPP, governor, turbo, min/max perf | `cpufreq/*`, `intel_pstate/*` | — | root |

Observações:
- **Não existe** `charge_control_end_threshold` neste modelo. O limite é binário (conservação ligada/desligada), então a UI não terá slider de percentual para esta máquina. A UI descobre as capacidades em tempo de execução e só mostra o que existir.
- Escritas em sysfs exigem root e o usuário não tem permissão. É o principal ponto de arquitetura (seção 3).

## 2. Funcionalidades

### Núcleo (equivalente ao Vantage)
1. **Painel inicial**: modelo, bateria %, estado de carga, tempo restante, perfil de energia atual, temperaturas, atalhos rápidos.
2. **Bateria**: alternar conservação / carga rápida / padrão / longa vida; saúde (`energy_full / energy_full_design`), ciclos, potência instantânea, tensão, fabricante/serial.
3. **Energia e desempenho**: perfis (economia/equilibrado/desempenho) via power-profiles-daemon, com fallback para `platform_profile`.
4. **Entrada e periféricos**: Fn Lock, backlight do teclado, mic mute, câmera on/off, carregamento USB.
5. **Tela**: brilho; modo noturno é opcional e fica para depois.
6. **Informações do sistema**: BIOS, versão, serial, memória, disco, kernel (DMI + `/proc`).
7. **Tema** claro/escuro/seguir sistema, aplicado na hora.
8. **Bandeja do sistema** (StatusNotifierItem) com ações rápidas.

### Sugestões extras
- **Histórico de bateria**: grava % / potência / temperatura em SQLite ou arquivo e mostra gráfico (24h, 7d) e tendência de degradação da saúde.
- **Regras automáticas**: "na tomada → desempenho; na bateria → economia"; "conservação ligada em casa, desligada em viagem" por perfil ou por rede Wi-Fi; "ao chegar a X% avisar".
- **Modo viagem**: um clique desliga a conservação e carrega até 100%; volta sozinho após o carregamento ou após N horas.
- **Notificações**: bateria saudável, temperatura alta, carregador lento ou USB-C fraco, ciclos acima do esperado.
- **Diagnóstico de carregador**: potência negociada pela porta USB-C (UCSI) e aviso de carregador fraco.
- **Perfis do usuário**: combinam perfil de energia, brilho, EPP e Fn Lock; ativados por atalho, bandeja ou regra.
- **Ajuste fino de CPU** (avançado): EPP, turbo on/off, teto de performance %. Fica oculto atrás de "Modo avançado".
- **CLI** (`rustvoltage-cli battery conservation on`) para scripts e atalhos do Niri.
- ~~Exportar relatório de saúde~~ — descartado pelo usuário.
- **Atalho global / D-Bus** próprio para integrar com o desktop (Hyprland, GNOME, KDE).

## 3. Arquitetura

Workspace Cargo com separação clara entre UI, lógica e privilégio:

```
RustVoltage/
├─ Cargo.toml                  # workspace
├─ crates/
│  ├─ rv-core/                 # tipos, descoberta de capacidades, leitura sysfs/UPower, regras, histórico
│  ├─ rv-helper/               # daemon/helper privilegiado, exposto via D-Bus do sistema
│  ├─ rv-app/                  # GUI Slint (binário principal) + tray
│  └─ rv-cli/                  # CLI usando rv-core + cliente D-Bus
├─ ui/                         # arquivos .slint, tema, componentes
│  └─ icons/phosphor/*.svg     # só os ícones usados (regular/fill/duotone)
├─ nix/                        # package.nix, module.nix (NixOS), devshell.nix
├─ flake.nix                   # packages, nixosModules.default, devShells, checks
└─ PLANO.md
```

**Privilégio (decisão central).** A GUI roda como usuário comum. As escritas em sysfs passam por `rv-helper`, um serviço systemd que:
- escuta no D-Bus do sistema (`zbus`) com interface pequena e tipada (`SetConservationMode(bool)`, `SetFnLock(bool)`, …);
- aplica **lista de permissão** de arquivos e valores válidos (nunca recebe caminho arbitrário);
- autoriza via **polkit** (`org.rustvoltage.*`), então ações sensíveis pedem autenticação e as comuns podem ser liberadas para o usuário ativo;
- persiste o estado desejado e reaplica após suspend/boot (a conservação costuma resetar em alguns firmwares).

No NixOS o ideal é entregar **módulo NixOS** (`services.rustvoltage.enable = true`) que instala o helper, a política polkit, o serviço systemd e o arquivo `.desktop`. Alternativa mais simples para o MVP: regras `udev` que dão `chgrp/chmod` nos arquivos sysfs; é mais frágil e menos seguro, então só serve como atalho de desenvolvimento.

**Fluxo de dados.** `rv-core` expõe um trait `Backend` por recurso (`Battery`, `PowerProfile`, `FnLock`, …). Cada backend implementa `probe()` (existe nesta máquina?), `read()` e `write()`. A GUI mostra apenas o que o `probe()` confirmar, o que mantém o app útil em outros Lenovos (IdeaPad/Yoga/Legion) sem ramificações.

**Assincronia.** `tokio` (runtime único) para D-Bus, timers de leitura e histórico; a UI Slint recebe atualizações via `slint::Weak` + `invoke_from_event_loop`. Leituras de bateria/temperatura por polling (2–5 s com a janela visível, 30–60 s oculta) e `UPower`/`PropertiesChanged` para eventos.

### Dependências principais
`slint`, `slint-build`, `zbus`, `tokio`, `serde`/`toml` (config), `rusqlite` ou arquivo binário simples (histórico), `ksni` ou `tray-icon` (bandeja), `notify-rust` (notificações), `tracing`, `thiserror`, `clap` (CLI), `directories`.

## 3.1 NixOS nativo (requisito)

O app é pensado para o NixOS primeiro. Ambiente de referência: flake com `nixpkgs` em `nixos-unstable`, Home Manager, compositor Wayland (Niri) com shell Noctalia, `power-profiles-daemon` e `upower` ativos, TLP desligado e um agente polkit em execução.

**Entregas do flake do projeto**
- `packages.default`: `rustPlatform.buildRustPackage` com `Cargo.lock` versionado (build offline no sandbox). Instala `rustvoltage` (GUI), `rustvoltage-helper`, `rustvoltage-cli`, o `.desktop`, os ícones do app, a política D-Bus e a ação polkit.
- `nixosModules.default`: `services.rustvoltage.enable = true;` configura tudo abaixo.
- `devShells.default`: toolchain, `pkg-config`, `wayland`, `libxkbcommon`, `fontconfig`, `libglvnd`, `vulkan-loader` e `LD_LIBRARY_PATH` com `/run/opengl-driver/lib` (padrão comum de devShells Rust no NixOS), para funcionar com `direnv`.
- `checks`: `cargo fmt`, `clippy`, testes e um teste de VM NixOS (helper contra sysfs falso).

**Execução sem caminhos do FHS**
- Winit e Slint carregam Wayland, xkbcommon e GL por `dlopen`; o pacote usa `makeWrapper` (ou `patchelf --add-rpath`) para que isso resolva dentro da store, mais `/run/opengl-driver/lib` para o driver de GPU.
- Ícones Phosphor, fontes de ícones e arquivos `.slint` ficam **embutidos no binário** (nada de caminho em runtime). Fontes de texto vêm do `fontconfig` do sistema.
- O helper e o app só chamam programas por caminho absoluto da store (`${pkgs.xxx}/bin/...`); nunca procuram no `PATH`.

**Módulo NixOS (`nix/module.nix`)**
- `systemd.services.rustvoltage-helper`: `Type=dbus`, `BusName=org.rustvoltage.Helper`, ativado sob demanda pelo D-Bus; `WantedBy` para reaplicar o estado salvo no boot e depois do resume (`sleep.target`).
- Endurecimento: `ProtectSystem=strict`, `ProtectHome=true`, `PrivateTmp`, `NoNewPrivileges`, `CapabilityBoundingSet` mínimo e `ReadWritePaths` só para os arquivos de sysfs da lista de permissão. Estado persistido em `StateDirectory=rustvoltage`.
- `services.dbus.packages` instala a política que deixa só o root possuir o nome do helper e todos os usuários chamarem os métodos (a autorização real é do polkit).
- `security.polkit`: ações `org.rustvoltage.battery`, `.devices`, `.power`; padrão `auth_admin_keep` e `allow_active` para as seguras. O módulo não substitui regras polkit já existentes; só acrescenta as suas.
- `environment.systemPackages` com o pacote e `xdg.mime`/`.desktop` para aparecer no lançador do Noctalia.
- Opções: `services.rustvoltage.{enable, package, restoreOnBoot, allowedUsers}`; e `programs.rustvoltage.autostartTray` via Home Manager, se quiser a bandeja ao entrar.
- Quando o módulo está ativo, o helper detecta e **não briga** com `power-profiles-daemon` (usa a API dele) e avisa se `tlp` estiver ligado.

**Como entra no sistema**
1. Em `flake.nix`: `rustvoltage.url = "github:jardel20/RustVoltage/v0.0.2";` (ou `git+file:///caminho/local` durante o desenvolvimento), com `inputs.nixpkgs.follows = "nixpkgs"`.
2. Adicionar `rustvoltage.nixosModules.default` à lista `modules` e `services.rustvoltage.enable = true;` em um módulo seu.
3. Testar com `nixos-rebuild test` (não vira geração de boot) e só depois `switch`; reversível com rollback.

**Integração com o ambiente**
- Scripts de OSD que só **leem** o LED do teclado não conflitam: o RustVoltage usa o mesmo LED via logind (como o `brightnessctl`). Ao mudar o backlight pelo app, dispara o OSD do Noctalia quando disponível.
- **Niri**: janela sem dependência de X11; decorações do cliente do Slint ou `no-frame` com barra própria (a decidir na fase 2). Regras de janela (tamanho, flutuante) podem ir no `niri.nix`.
- **Bandeja**: precisa de um host StatusNotifierItem; a fase 6 começa verificando se o Noctalia tem um. Se não tiver, a bandeja fica opcional e o atalho rápido vira um comando de CLI para o Noctalia/Niri.
- **Rust**: usar a toolchain do nixpkgs e confirmar que a versão cobre o mínimo exigido pelo Slint na versão escolhida.

## 4. Interface (Slint)

- **Layout**: barra lateral recolhível com ícones Phosphor + conteúdo em cartões; cantos arredondados (12–16 px), bastante respiro, tipografia clara; animações curtas (150–200 ms) em hover, troca de página e toggles.
- **Tema claro/escuro**: um `global Theme` com tokens (superfície, superfície elevada, texto, texto secundário, borda, acento, sucesso/aviso/erro). A propriedade `Palette.color-scheme` do Slint dá o tema do sistema; a escolha do usuário (`Claro | Escuro | Sistema`) é salva na configuração e sobrepõe. Todos os componentes leem apenas de `Theme`.
- **Ícones Phosphor**: o Phosphor distribui SVGs (`regular`, `bold`, `fill`, `duotone`, …). Copiar para `ui/icons/phosphor/` apenas os usados (`battery-charging`, `battery-full`, `lightning`, `gauge`, `fan`, `thermometer`, `keyboard`, `microphone-slash`, `webcam`, `sun`, `moon`, `monitor`, `gear`, `chart-line-up`, `clock-counter-clockwise`, `bell`, `shield-check`, `info`, …) e carregá-los com `@image-url`, usando `colorize` para seguir o tema. A licença do Phosphor é MIT; incluir o aviso de licença no repositório.
- **Componentes próprios**: `Card`, `ToggleRow`, `SegmentedControl`, `StatTile`, `LineChart` (desenhado com `Path`), `ArcGauge` para bateria, `SideNav`. Os widgets `std-widgets` ficam só onde servirem, porque o estilo deles é difícil de uniformizar com o visual moderno.
- **Telas**: Início · Bateria · Energia · Dispositivos · Histórico · Regras · Sistema · Configurações.
- **Renderer**: começar com o padrão (femtovg/software) e avaliar `renderer-skia` se o desempenho de gráficos ou a qualidade das fontes pedir. Requisito: funcionar bem em Wayland.

## 5. Fases

| Fase | Entrega | Critério de pronto |
|---|---|---|
| 0 — Base | Workspace, `flake.nix` com `packages.default` e `devShells.default`, `.envrc` (direnv), checks (`fmt`, `clippy`, `test`) | `nix build` e `cargo run` abrem a janela Slint vazia no seu NixOS (Niri/Wayland), sem `LD_LIBRARY_PATH` manual no pacote |
| 1 — Leitura | `rv-core` com `probe()`/`read()` de bateria, perfil, temperaturas, DMI; tela Início + Bateria somente leitura | Valores batem com `upower -i` e `sensors` |
| 2 — Tema e design | `Theme`, claro/escuro/sistema, componentes e ícones Phosphor, navegação lateral | Troca de tema sem reiniciar; todas as telas nos dois temas |
| 3 — Escrita privilegiada | `rv-helper` + D-Bus + polkit + `nixosModules.default`; conservação, Fn Lock, câmera, USB, fan | Com `nixos-rebuild test`, alternar conservação na GUI altera o sysfs (prompt polkit aparece no Niri) e sobrevive a suspend/reboot; teste de VM passa |
| 4 — Energia | Perfis via PPD, EPP/turbo (avançado), brilho e backlight do teclado | Mudança aparece em `powerprofilesctl` |
| 5 — Histórico e regras | Coleta, gráficos, regras por tomada/bateria/Wi-Fi, modo viagem, notificações | Regra dispara ao plugar o carregador |
| 6 — Bandeja e CLI | Tray, `rustvoltage-cli`, interface D-Bus pública | Fechar a janela mantém o app na bandeja |
| 7 — Acabamento | Testes, i18n (pt-BR + en) com `@tr`, README com instruções de `/etc/nixos`, ícone do app, repositório Git para o input do flake | `nixos-rebuild switch` com o módulo entrega app + serviço funcionando após reboot |

## 6. Testes e riscos

- **Testes**: backends sobre uma árvore sysfs falsa em diretório temporário (o caminho raiz é parametrizável); testes unitários das regras; verificação de capturas da UI nos dois temas.
- **Segurança**: o helper valida valores e usa lista de permissão; nada de caminho vindo do cliente; polkit para ações; log de toda escrita.
- **Compatibilidade**: modelos Lenovo diferem (alguns têm `charge_control_end_threshold`, `thinkpad_acpi`, `legion`). O desenho por capacidades já cobre isso; começar só com o 83GM.
- **Firmware**: `fan_mode` e alguns controles não são bem documentados; antes de expor na UI, testar e entender o significado dos valores (leitura apenas até confirmar).
- **Sobreposição com outros daemons**: PPD e TLP podem competir com o app; detectar e avisar, nunca brigar.

## 7. Decisões tomadas (2026-12-18)

- Escopo: **tudo** do plano, exceto exportação de relatório de saúde.
- Histórico em **SQLite** (`rusqlite` com `bundled`); bandeja com **ksni** (o Noctalia expõe `org.kde.StatusNotifierWatcher`); notificações via `org.freedesktop.Notifications` (Noctalia).
- Idiomas pt-BR + en via `@tr` com traduções embutidas (`with_bundled_translations`, sem gettext em runtime).
- Bateria: `charge_types` e `conservation_mode` controlam o mesmo recurso no `ideapad_laptop`; a UI mostra **um** seletor de modo de carga e usa `conservation_mode` só quando `charge_types` não existir.
- Contrato D-Bus em `crates/rv-dbus` (fonte única da interface, chaves permitidas e ações polkit).
- Versões fixadas: Slint 1.19.1, zbus 6.7.0, ksni 0.3.9, tokio 1.54.
