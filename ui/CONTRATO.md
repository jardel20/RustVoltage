# Contrato UI ↔ Rust

Este documento é a referência para a integração: tudo o que a UI Slint lê ou dispara.
Fonte: `ui/contract.slint` (structs, enums e `AppState`), reexportado por `ui/app-window.slint`.

## Como o Rust acessa

```rust
slint::include_modules!();            // gera AppWindow, structs, enums e globals
let ui = AppWindow::new()?;
let app = ui.global::<AppState>();     // dados: app.set_battery(...); ações: app.on_set_power_profile(|p| ...)
ui.global::<Theme>().set_mode(ThemeMode::Dark);
```

- Nomes Rust: propriedades `kebab-case` viram `snake_case` (`fn-lock` → `fn_lock`; `set_fn_lock`, `get_fn_lock`).
- Enums viram variantes CamelCase (`PowerProfile::Economy`, `ChargeState::NotCharging`, `RuleCondition::None`).
- Structs têm `Default` (use `..Default::default()`).
- `ModelRc::new(VecModel::from(vec![...]))` para listas; `ModelRc::from(Rc<VecModel<T>>)` quando o Rust precisa alterar a lista depois.
- Dados vêm do Rust (`in property`): a UI nunca os altera. Ações da UI são `callback`s: a UI não muda o estado; o Rust grava e atualiza a propriedade.
- Exceções: `AppState.current-page` (`in-out`), `AppWindow.nav-expanded` (`in-out`, barra recolhida ou não) e `Theme.mode` (`in-out`, definido pelo Rust a partir de `settings.theme`).

## Tradução (i18n)

- Texto-fonte em inglês com `@tr("...")`. Traduções pt_BR em `ui/translations/pt_BR/LC_MESSAGES/rv-app.po`.
- O domínio do `.po` é o nome do pacote (`CARGO_PKG_NAME` = `rv-app`), não `rustvoltage`. O `build.rs` já desativa o contexto padrão (`DefaultTranslationContext::None`), então os `msgid` são só o texto.
- Idioma em runtime: **depois** de `AppWindow::new()` (a seleção precisa do contexto Slint):
  - `slint::select_bundled_translation("pt_BR")` para português;
  - `slint::select_bundled_translation("")` ou `"en"` para o texto-fonte em inglês.
- Textos montados pelo Rust (mensagens de toast, `Banner` de helper quando vier com `message`, `helper.message`, `system.*`, `profile.name`, `rule.name`) não são traduzidos pela UI: o Rust deve enviá-los no idioma escolhido.

## Globals e tipos

### `Theme` (ui/theme.slint)
| Propriedade | Quem escreve | Valores |
|---|---|---|
| `mode: ThemeMode` (in-out) | Rust | `ThemeMode.light` / `dark` / `system`. Padrão `light` (também no valor inicial em Slint). `system` segue `Palette.color-scheme`. |
| `dark` (out) | Slint | bool calculado a partir de `mode` e do sistema |

Tokens de cor e medida (somente leitura) estão em `ui/theme.slint`.

### `AppState` (ui/contract.slint)

**Navegação**
| Propriedade | Tipo | Quem escreve | Observação |
|---|---|---|---|
| `current-page` | `Page` (in-out) | UI ao clicar; Rust pode definir | `Page.home`, `battery`, `power`, `devices`, `history`, `rules`, `system`, `settings` |

**Dados (in property, escritos pelo Rust)**
| Propriedade | Tipo | Usado em |
|---|---|---|
| `caps` | `Capabilities` | todas as telas (esconde ou desabilita) |
| `helper` | `HelperVm` | banner global quando `state != ok` |
| `battery` | `BatteryVm` | Início, Bateria |
| `charger` | `ChargerVm` | Início |
| `power` | `PowerVm` | Energia, Início |
| `devices` | `DevicesVm` | Dispositivos, Início |
| `system` | `SystemVm` | Início (modelo), Sistema |
| `sensors` | `[SensorVm]` | Início (primeiro sensor = temperatura da CPU) |
| `history` | `HistoryVm` | Histórico |
| `rules` | `[RuleVm]` | Regras |
| `profiles` | `[UserProfileVm]` | Início, Regras |
| `settings` | `SettingsVm` | Configurações, Energia (`advanced`) |
| `actions` | `ActionStates` | estados ocupado/erro por ação |
| `toast-message` | string | toast |
| `toast-kind` | `ToastKind` | toast |
| `toast-serial` | int | toast (ver protocolo abaixo) |

**Ações (callbacks, implementadas pelo Rust)**
| Callback | Argumentos | Efeito esperado no Rust |
|---|---|---|
| `page-selected(Page)` | página | opcional: carregar dados da página |
| `refresh-now()` | – | forçar leitura imediata |
| `helper-retry()` | – | tentar de novo conectar ao helper |
| `set-charge-mode(string)` | `"Fast"` / `"Standard"` / `"Long_Life"` | gravar `charge_types` |
| `set-conservation-mode(bool)` | liga/desliga | gravar `conservation_mode` (só se `caps.conservation-toggle`) |
| `start-travel-mode(bool, int)` | `até encher?`, `horas` (0 = sem prazo) | iniciar modo viagem |
| `cancel-travel-mode()` | – | cancelar modo viagem |
| `set-power-profile(PowerProfile)` | perfil | PPD (ou `platform_profile` como fallback) |
| `set-epp(string)` | valor de `power.epp-options` | gravar EPP |
| `set-turbo(bool)` | – | turbo da CPU |
| `set-perf-cap(int)` | 10..100 | teto de desempenho (%) |
| `set-fn-lock(bool)` | – | Fn Lock |
| `set-camera(bool)` | – | energia da câmera |
| `set-usb-charging(bool)` | – | carregamento USB com notebook desligado |
| `set-kbd-backlight(int)` | 0..`devices.kbd-backlight-max` | backlight do teclado |
| `set-brightness(int)` | 0..100 (a UI envia 1..100) | brilho da tela |
| `history-range-changed(string)` | `"24h"` / `"7d"` / `"30d"` | recalcular `history` |
| `rule-save(RuleVm)` | regra | `id == ""` cria; senão atualiza |
| `rule-delete(string)` | id | excluir regra |
| `rule-set-enabled(string, bool)` | id, habilitada | alternar regra |
| `profile-save(UserProfileVm)` | perfil | `id == ""` cria; senão atualiza |
| `profile-delete(string)` | id | excluir perfil |
| `profile-activate(string)` | id | aplicar perfil e marcar `active` |
| `set-setting-text(string, string)` | chave, valor | ver "Chaves de configuração" |
| `set-setting-bool(string, bool)` | chave, valor | idem |
| `set-setting-int(string, int)` | chave, valor | idem |
| `copy-system-info()` | – | copiar a ficha da tela Sistema e mostrar toast |

## Structs

### `Capabilities`
- `flip-to-boot` (bool): o atributo Flip to Boot existe nesta máquina.
Todos `bool`. `false` = a UI esconde ou desabilita (com explicação) o recurso.
| Campo | Significado |
|---|---|
| `charge-type-selector` | existe `charge_types` → seletor de 3 opções (senão, `conservation-toggle` vira chave) |
| `conservation-toggle` | existe `conservation_mode` |
| `platform-profile` | existe `platform_profile` |
| `power-profiles-daemon` | PPD responde no D-Bus |
| `epp`, `turbo`, `perf-cap` | ajustes avançados de CPU |
| `fn-lock`, `camera`, `usb-charging`, `fan-mode`, `kbd-backlight`, `brightness`, `mic-mute-led` | dispositivos |
| `charger-ucsi` | carregador disponível (tela Início): porta USB-C (UCSI ou Type-C) |
| `wifi` | SSID disponível para regras |

Perfis de energia são exibidos quando `platform-profile || power-profiles-daemon`.

### `HelperVm`
| Campo | Tipo | Valores |
|---|---|---|
| `version` | string | versão do helper, `""` se indisponível |
| `state` | `HelperState` | `ok` / `missing` / `outdated` / `error` (`!= ok` mostra o banner global) |
| `message` | string | texto do banner (já traduzido pelo Rust) |

### `BatteryVm`
- `charge-limit` (int): limite de carga em %, 80..99 quando ativo; `100` = sem limite (ou indisponível). Vem da propriedade `ChargeLimit` do helper, em que `0` significa desligado.
| Campo | Tipo | Unidade / valores |
|---|---|---|
| `percent` | int | 0..100 |
| `state` | `ChargeState` | `unknown` / `charging` / `discharging` / `full` / `not-charging` |
| `minutes-remaining` | int | minutos; `-1` = desconhecido |
| `health-percent` | float | `energy_full / energy_full_design * 100` |
| `cycles` | int | ciclos; `-1` = desconhecido |
| `energy-now-wh`, `energy-full-wh`, `energy-design-wh` | float | Wh |
| `power-w` | float | W, sempre positivo |
| `voltage-v` | float | V |
| `technology`, `manufacturer`, `model`, `serial` | string | texto |
| `charge-mode` | string | `"Fast"` / `"Standard"` / `"Long_Life"`; `""` = ausente |
| `conservation-on` | bool | `conservation_mode` |
| `travel` | `TravelVm` | ver abaixo |

### `TravelVm`
| Campo | Tipo | Valores |
|---|---|---|
| `active` | bool | modo viagem ligado |
| `until-full` | bool | `true` = até encher |
| `minutes-left` | int | minutos restantes no prazo; `-1` se "até encher" ou inativo |

### `ChargerVm`
Fonte: `rv_core::usbc::summarize` (tomada `Mains`, portas Type-C, UCSI só com valor > 0, bateria). Não há potência "negociada" inventada: a UI mostra só o que o kernel informa.
| Campo | Tipo | Valores |
|---|---|---|
| `connected` | bool | tomada conectada (`Mains` online) |
| `port` | string | porta que fornece energia, numerada a partir de 1 (ex.: `"USB-C 1"`); `""` se nenhuma |
| `mode` | `ChargerMode` | `unknown` / `usb-pd` / `usb-3a` / `usb-1-5a` / `usb-default` (`power_operation_mode` da porta) |
| `level` | `ChargerLevel` | `none` (fora da tomada) / `weak` / `ok` / `unknown`. Selo: Adequado, Fraco, Conectado, Na bateria |
| `charging` | bool | bateria em `Charging` |
| `conservation` | bool | `charge_types` = `Long_Life` ou `conservation_mode` = 1 |
| `charge-text` | string | potência entrando na bateria formatada no idioma (ex.: `"23,4"`); `""` sem carga |
| `battery-text` | string | consumo da bateria formatado (ex.: `"6,5"`) |

Regras do veredito: `none` sem tomada; com UCSI > 0 pela potência (limiar `settings.notify-weak-charger`); `ok` com PD ou 3,0 A; `weak` com 1,5 A ou modo padrão; sem modo, `weak` só com carga observada abaixo do limiar, senão `unknown`.

### `PowerVm`
| Campo | Tipo | Valores |
|---|---|---|
| `profile` | `PowerProfile` | `economy` / `balanced` / `performance` |
| `epp` | string | valor atual, `""` se indisponível |
| `epp-options` | `[string]` | opções do driver, ex.: `"balance_performance"` |
| `turbo-on` | bool | |
| `perf-cap-percent` | int | 10..100 |

### `DevicesVm`
| Campo | Tipo | Valores |
|---|---|---|
| `fn-lock`, `camera-on`, `usb-charging-on`, `mic-mute-led-on` | bool | |
| `fan-mode-value` | int | `0` silencioso, `1` padrão, `4` dissipação eficiente; `2` = limpeza de poeira em andamento; `-1` = não lido |
| `flip-to-boot-on` | bool | Flip to Boot ligado (só exibido com `caps.flip-to-boot`) |
| `kbd-backlight`, `kbd-backlight-max` | int | nível atual e máximo |
| `brightness-percent` | int | 0..100 |

### `SystemVm`
Strings: `model`, `bios-version`, `cpu`, `memory` (ex.: `"16 GB"`), `kernel`, `os`, `hostname`, `app-version`, `helper-version` (`""` = não respondeu). `disks: [string]`.

### `SensorVm`
| Campo | Tipo | Valores |
|---|---|---|
| `name` | string | ex.: `"CPU (coretemp)"`, `"NVMe"` |
| `celsius` | float | °C |
| `valid` | bool | `false` = sem leitura (mostra "indisponível") |

A temperatura principal do Início é `sensors[0]`: o Rust deve colocar o sensor da CPU na primeira posição.

### `SeriesVm` (gráficos prontos)
| Campo | Tipo | Significado |
|---|---|---|
| `has-data` | bool | `false` mostra o texto de vazio |
| `line-commands` | string | caminho SVG da linha, viewbox **1000 × 1000**, `y` cresce para baixo. Ex.: `"M 0 500 L 100 480 ..."` |
| `area-commands` | string | mesma linha fechada até a base: `... L 1000 1000 L 0 1000 Z` |
| `top-label`, `mid-label`, `bottom-label` | string | rótulos do eixo Y (ex.: `"100 %"`) |
| `start-label`, `end-label` | string | rótulos do eixo X (ex.: `"17/12 22:00"`) |
| `last-value` | string | último valor formatado |

Normalização: `y = 1000 - (valor - mín) / (máx - mín) * 1000`, com `x` distribuído de 0 a 1000.

### `HistoryVm`
| Campo | Tipo | Valores |
|---|---|---|
| `range` | string | `"24h"` / `"7d"` / `"30d"` |
| `battery`, `power`, `temperature`, `health` | `SeriesVm` | % / W / °C / % de saúde |
| `samples` | int | número de amostras no período |

### `RuleConditionVm` / `RuleActionVm` / `RuleVm`
- `RuleConditionVm { kind: RuleCondition, number: float, text: string }`
  - `number`: % para `battery-below`/`battery-above`; °C para `cpu-above`.
  - `text`: SSID para `wifi-same`/`wifi-different`.
- `RuleActionVm { kind: RuleAction, text: string, value: string }`
  - `set-profile`: `value` = `"economy"` / `"balanced"` / `"performance"`.
  - `apply-profile`: `text` = id do perfil do usuário.
  - `set-setting`: `text` = chave (`"epp"`, `"turbo"`, `"fn-lock"`, `"brightness"`), `value` = valor em texto.
  - `notify`: `text` = mensagem (vazia = mensagem padrão do Rust).
- `RuleVm { id, name, enabled, cond-a, cond-b, action }`. Uma regra tem uma ou duas condições (E lógico). `cond-b.kind == none` = não usada. `id == ""` ao criar.
- Texto legível da regra ("Quando na tomada, então …") é montado pela UI com `@tr`; o Rust não envia resumo.

Enum `RuleCondition`: `none`, `on-ac`, `on-battery`, `battery-below`, `battery-above`, `wifi-same`, `wifi-different`, `cpu-above`.
Enum `RuleAction`: `none`, `set-profile`, `set-setting`, `apply-profile`, `notify`.

### `UserProfileVm`
| Campo | Tipo | Valores |
|---|---|---|
| `id`, `name` | string | |
| `icon` | string | `"house"`, `"airplane"`, `"lightning"`, `"leaf"`, `"rocket"`, `"user-circle"` |
| `power` | `PowerProfile` | perfil de energia |
| `brightness-percent` | int | 0..100; `-1` = não alterar |
| `backlight` | int | nível; `-1` = não alterar |
| `fn-lock` | int | `-1` = não alterar, `0` = desligado, `1` = ligado |
| `epp` | string | `""` = não alterar |
| `active` | bool | perfil aplicado agora (só um por vez) |

### `SettingsVm`
| Campo | Tipo | Valores |
|---|---|---|
| `theme` | string | `"light"` (padrão) / `"dark"` / `"system"` (o Rust aplica em `Theme.mode`) |
| `language` | string | `"system"` / `"pt-BR"` / `"en"`. Com `"system"`, o **Rust** resolve: `LANG` começando com `pt` → `"pt-BR"`, senão `"en"`. A UI não lê o locale do sistema. |
| `advanced` | bool | mostra ajustes avançados de CPU |
| `start-minimized`, `close-to-tray` | bool | comportamento de janela/bandeja |
| `refresh-visible-s` | int | 2..10 s |
| `refresh-hidden-s` | int | 30..120 s |
| `history-days` | int | 7..365 |
| `notify-enabled` | bool | notificações ligadas |
| `notify-low-battery` | int | % (5..50) |
| `notify-high-temp` | int | °C (60..100) |
| `notify-weak-charger` | int | W (20..100) |
| `notify-cycles` | int | ciclos (100..1000) |

#### Chaves de configuração
- `set-setting-text`: `"theme"` (`system`/`light`/`dark`), `"language"` (`system`/`pt-BR`/`en`).
- Idioma: o Rust chama `slint::select_bundled_translation("pt_BR")` para português ou `""` para o inglês-fonte, **depois** de `AppWindow::new()`. Chamar antes não tem efeito. Sem chamada, o padrão é pt_BR.
- `set-setting-bool`: `"advanced"`, `"start-minimized"`, `"close-to-tray"`, `"notify-enabled"`.
- `set-setting-int`: `"refresh-visible-s"`, `"refresh-hidden-s"`, `"history-days"`, `"notify-low-battery"`, `"notify-high-temp"`, `"notify-weak-charger"`, `"notify-cycles"`.

### `ActionStatus` / `ActionStates`
`ActionStatus { busy: bool, error: string }`. `ActionStates` tem um campo por ação:
`charge-mode`, `conservation`, `travel`, `power-profile`, `epp`, `turbo`, `perf-cap`, `fn-lock`, `camera`, `usb-charging`, `kbd-backlight`, `brightness`, `rule-save`, `profile-save`, `settings`.
- Esta é a **única** fonte de ocupado/erro. Não existem `busy`/`error` em `BatteryVm`, `TravelVm`, `PowerVm`, `DevicesVm` nem `available` em `HelperVm`.
- Mapeamento: modo viagem → `actions.travel`; EPP → `actions.epp` (a UI desabilita os chips de EPP com `busy`); demais controles seguem o nome da ação.
- `busy = true` durante a gravação; desabilita o controle e mostra "Aplicando…".
- `error` não vazio mostra o erro em vermelho embaixo do controle. Limpe ao concluir com sucesso.

## Áudio, Hardware Scan e SSD
- `AudioVm` (`audio`): `output-enabled` (preset diferente de `off`), `preset`, `eq-gains` (10 bandas, dB, já com a curva efetiva da predefinição), `noise-suppression`, `conference`, estado do motor (`pipewire-running`, `engine-running`, `output-running`, `input-running`, `output-target`, `input-target`), `error` (pt-BR) e `applying`. O Rust aplica o motor num worker (`spawn_blocking`) e a UI só recebe o resultado.
- Equalizador: arrastar uma banda envia `audio-set-band`; o Rust aplica com debounce de 400 ms. Predefinições: a curva da predefinição vira a base do personalizado.
- `DiagCardVm` (`diag`): `kind`, `status`, `summary` (vem do backend em pt-BR, tratado como dado), `last-run` (data local, "" = nunca), `details` (`DiagDetailVm`: `label`, `value`, `status`), `running`, `percent` e `progress`. Testes de tela e teclado não passam pelo Rust (ver `components/pixel-test.slint` e `pages/diagnostics.slint`).
- `SsdDeviceVm` (`ssd-devices`): um por dispositivo lido pelo helper. Campos numéricos com `-1` = desconhecido. `wear-percent` é o percentual usado (NVMe pode passar de 100). `ssd-wear-series` e `ssd-written-series` são `SeriesVm` (desgaste em % e GB gravados por dia, diferença entre dias consecutivos da tabela `ssd_health`).
- Gravação do SSD: uma linha por dia no histórico (`history.record_ssd`), na primeira leitura bem-sucedida do dia. Leitura automática a cada 10 min com o helper ligado e ao abrir a tela.
- Alertas de SSD (`SsdWear`, `SsdSpareLow`, `SsdMediaErrors`, `SsdCriticalWarning`) passam pelo fluxo de notificações existente.

## Enums
- `Page`: `home`, `battery`, `power`, `devices`, `audio`, `history`, `rules`, `diagnostics`, `ssd`, `system`, `settings`.
- `AudioPresetVm`: `off`, `dynamic`, `movie`, `music`, `voice`, `laptop-speakers`, `custom`.
- `ConferenceVm`: `normal`, `only-my-voice`, `room-many-voices`, `custom`.
- `DiagStatusVm`: `none` (nunca executado), `pass`, `warning`, `fail`, `skipped`, `cancelled`.
- `SsdSmartVm`: `unknown`, `ok`, `fail`.
- `ChargeState`: `unknown`, `charging`, `discharging`, `full`, `not-charging`.
- `PowerProfile`: `economy`, `balanced`, `performance`.
- `HelperState`: `ok`, `missing`, `outdated`, `error`.
- `ToastKind`: `info`, `success`, `warning`, `error`.
- `RuleCondition`, `RuleAction`: ver acima.
- `ThemeMode` (theme.slint): `system`, `light`, `dark`.
- `ChargerMode`: `unknown`, `usb-pd`, `usb-3a`, `usb-1-5a`, `usb-default`. `ChargerLevel`: `none`, `weak`, `ok`, `unknown`.

## Toast e banners
- **Toast**: o Rust preenche `toast-message` e `toast-kind` e **incrementa** `toast-serial` a cada mensagem. A UI mostra por ~4 s; mensagem nova substitui a atual. Toque para fechar.
- **Banner do helper**: aparece no topo de todas as telas quando `helper.state != ok`, com `helper.message` e botão "Tentar de novo" (`helper-retry`).
- Avisos locais de tela (ex.: "Perfis de energia indisponíveis", "Carregador fraco") são derivados de `caps` e de `charger.weak`; o Rust não precisa enviá-los.

## Telas e campos usados
| Tela | Dados | Ações |
|---|---|---|
| Início | `battery`, `power`, `sensors[0]`, `charger`, `devices`, `profiles`, `caps` | `set-power-profile`, `set-fn-lock`, `set-camera`, `start/cancel-travel-mode`, `profile-activate` |
| Bateria | `battery`, `caps`, `actions.charge-mode`, `actions.conservation`, `actions.travel` | `set-charge-mode`, `set-conservation-mode`, `start/cancel-travel-mode` |
| Energia | `power`, `caps`, `settings.advanced`, `actions.power-profile`, `actions.epp`, `actions.turbo`, `actions.perf-cap` | `set-power-profile`, `set-epp`, `set-turbo`, `set-perf-cap` |
| Bateria (limite) | `battery.charge-limit`, `caps.charge-type-selector`, `actions.charge-limit` | `set-charge-limit` (80..100; 100 = sem limite) |
| Dispositivos | `devices`, `caps`, `actions.fn-lock`, `actions.camera`, `actions.usb-charging`, `actions.kbd-backlight`, `actions.brightness`, `actions.fan-mode`, `actions.fan-clean`, `actions.flip-to-boot` | `set-fn-lock`, `set-camera`, `set-usb-charging`, `set-kbd-backlight`, `set-brightness`, `set-fan-mode` (0, 1, 4), `fan-dust-cleaning` (segundos), `set-flip-to-boot` |
| Áudio | `audio` | `audio-set-output`, `audio-set-preset` (`off`, `dynamic`, `movie`, `music`, `voice`, `laptop`, `custom`), `audio-set-band` (banda 0..9, dB), `audio-set-noise`, `audio-set-conference` (`normal`, `solo`, `sala`), `audio-refresh` |
| Diagnóstico | `diag` (um `DiagCardVm` por tipo, na ordem memory, disk, battery, cpu, thermal, wireless, firmware, full), `pixel-test-on` (overlay do teste de pixels) | `diag-run` (tipo), `diag-cancel` (tipo), `pixel-test-changed` (entra e sai da tela cheia) |
| Saúde do SSD | `ssd-devices`, `ssd-wear-series`, `ssd-written-series`, `ssd-notice` | `ssd-refresh` |
| Histórico | `history` | `history-range-changed` |
| Regras | `rules`, `profiles`, `devices.kbd-backlight-max`, `caps`, `actions.rule-save`, `actions.profile-save` | `rule-save`, `rule-delete`, `rule-set-enabled`, `profile-save`, `profile-delete`, `profile-activate` |
| Sistema | `system`, `helper` | `copy-system-info` |
| Configurações | `settings`, `actions.settings` | `set-setting-*` |

## Traduções
- Domínio do gettext = `CARGO_PKG_NAME`, então o catálogo é `ui/translations/pt_BR/LC_MESSAGES/rv-app.po` (não `rustvoltage.po`). Não há setter para mudar isso no slint-build 1.19.1.
- Fonte em inglês; `msgstr` em português. Todo `@tr` do código tem entrada no `.po`.

## Demo e captura (crates/rv-app/src/demo.rs, shot.rs)
A demo com dados falsos roda com `rustvoltage --demo`. O app real aceita as variáveis de captura abaixo (`RV_DEMO_PAGE`, `RV_DEMO_THEME`, `RV_DEMO_LANG`, `RV_DEMO_SHOT`). Variáveis só da demo:
- `RV_DEMO_PAGE`: `home` (padrão), `battery`, `power`, `devices`, `history`, `rules`, `system`, `settings`.
- `RV_DEMO_THEME`: `light` (padrão, igual ao app), `system`, `dark`.
- `RV_DEMO_LANG`: `pt-BR` (padrão) ou `en`. Troca ao vivo pela tela Configurações (chama `select_bundled_translation`).
- `RV_DEMO_STATE=degraded`: helper ausente (banner), capacidades desligadas, regras vazias, carregador fraco, modo viagem com 125 min, bateria descarregando (192 min) e um toast de aviso.
- `RV_DEMO_STATE=carregando`: na tomada, carregando a 23,4 W (USB PD).
- `RV_DEMO_STATE=bateria`: fora da tomada, consumindo 6,5 W da bateria.
- Sem `RV_DEMO_STATE`: na tomada, sem carregar (conservação), USB PD.
- `RV_DEMO_ADVANCED=1`: liga o modo avançado (tela Energia com EPP, turbo e teto de desempenho).
- `RV_DEMO_SHOT=caminho.png`: salva um PNG da janela (snapshot, não a tela inteira) após ~1,5 s e encerra.

## Alterações de UI na integração
Motivo: o contrato não trazia "helper ausente" por tela. Controles que escrevem pelo helper ficaram condicionados a `AppState.helper.state == HelperState.ok`, sem mudar `caps` (que continua vindo da leitura do hardware).
- `pages/battery.slint`: seletor de modo de carga, toggle de conservação e botões de modo viagem desabilitados sem helper; toggle de conservação mostra `unavailable` ("Precisa do helper do RustVoltage.").
- `pages/devices.slint`: toggles de Fn Lock, câmera e carregamento USB mostram `unavailable` sem helper (a mensagem de "não disponível neste aparelho" continua quando o helper existe).
- `pages/power.slint`: chips de EPP, slider de teto de desempenho e toggle de turbo desabilitados sem helper.
- `pages/home.slint`: chips de modo viagem, Fn Lock e Câmera desabilitados sem helper.
- Importado `HelperState` nessas quatro páginas.
