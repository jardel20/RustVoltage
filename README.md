# RustVoltage

Utilitário para notebooks Lenovo no Linux, no estilo do Lenovo Vantage. Escrito em Rust com
interface Slint, pensado primeiro para o **NixOS** e para o Wayland (compositor Niri).

> Status: em desenvolvimento (versão 0.0.2; fases 0 a 7 do `PLANO.md`).

## O que faz

- **Início e Bateria**: estado de carga, saúde e modo de carga (conservação e tipos de carga).
- **Energia**: perfis via `power-profiles-daemon`, EPP e turbo da CPU (avançado) e brilho.
- **Bateria**: limite de carga de 80 a 100% (o firmware para em cerca de 80%; abaixo disso não é possível).
- **Dispositivos**: Fn Lock, câmera, carregamento por USB, Flip to Boot e ventilador (modo de
  preferência e limpeza de poeira temporária), quando o modelo expõe esses controles.
- **Áudio**: aprimoramento de saída com predefinições e equalizador de 10 bandas, supressão de
  ruído e modos de conferência do microfone, pelo PipeWire. A supressão de ruído só liga ou
  desliga nesta versão do PipeWire.
- **Diagnóstico (Hardware Scan)**: testes de memória, disco (SMART), bateria, CPU, temperatura,
  rede sem fio e firmware, além de teste de pixels e de teclado na própria tela.
- **Saúde do SSD**: desgaste, reserva, bytes gravados, horas ligado, erros de mídia e temperatura,
  com gráficos por dia. Precisa das permissões extras do helper (abaixo).
- **Histórico e regras**: coleta de métricas, gráficos e regras por tomada, bateria ou Wi-Fi.
- **Bandeja e CLI**: ícone na bandeja (StatusNotifierItem) e `rustvoltage-cli` para scripts
  (`fan`, `battery limit`, `device flip-to-boot`, `diag run|last`, `ssd`, `audio` e `status`).
- Tema claro, escuro ou do sistema; interface em português (pt-BR) e inglês.

Cada recurso só aparece se o `probe()` confirmar que o hardware o suporta, então o app é útil em
outros Lenovo (IdeaPad, Yoga, Legion) sem ramificações.

## Capturas de tela

_Em breve. As imagens ficarão em `docs/screenshots/`, nas versões claro e escuro._

### Permissões do helper para o SMART

A leitura SMART (saúde do SSD e o teste de disco) usa comandos NVMe de administração e SG_IO.
O módulo NixOS já dá ao serviço `rustvoltage-helper` as capacidades `CAP_SYS_ADMIN` e
`CAP_SYS_RAWIO`, que são as mínimas para isso. Sem elas, as telas de SSD e o teste de disco
mostram "ignorado" com o motivo, e o restante do app continua funcionando.

## Arquitetura em resumo

- `rv-app` (`rustvoltage`): GUI Slint, roda como usuário comum.
- `rv-helper` (`rustvoltage-helper`): daemon privilegiado no D-Bus do sistema
  (`org.rustvoltage.Helper`). Só escreve valores de uma lista de permissão, e cada escrita
  passa pelo polkit (`org.rustvoltage.*`).
- `rv-cli` (`rustvoltage-cli`): CLI sobre o mesmo contrato D-Bus.
- `rv-core`: leitura de sysfs e UPower, regras e histórico.
- `rv-dbus`: contrato D-Bus (nomes, chaves permitidas e ações polkit) em um único lugar.

## Desenvolvimento

Com Nix (recomendado):

```sh
echo "use flake" > .envrc && direnv allow   # ou: nix develop
cargo run -p rv-app
```

O `devShells.default` traz o toolchain Rust, `pkg-config` e as bibliotecas de runtime (Wayland,
xkbcommon, GL, Vulkan, fontconfig). O `LD_LIBRARY_PATH` é configurado no shell de
desenvolvimento, mas o pacote instalado não depende dele.

Verificações:

```sh
nix flake check     # pacote, fmt, clippy e teste de VM NixOS
cargo test --workspace
```

## Build

```sh
nix build           # gera ./result com bin/rustvoltage, bin/rustvoltage-helper e bin/rustvoltage-cli
./result/bin/rustvoltage
```

Dentro do pacote, as bibliotecas de runtime entram no RUNPATH do binário GUI (não em
`LD_LIBRARY_PATH`, que vazaria para processos filhos). `/run/opengl-driver/lib` vem primeiro,
então o driver de GPU do NixOS é usado.

## Instalação no NixOS

O módulo instala o app, o helper e a política D-Bus e polkit, além do serviço
`rustvoltage-helper`.

1. No `flake.nix` do seu sistema (`/etc/nixos`), adicione a entrada:

   ```nix
   inputs.rustvoltage.url = "github:jardel20/RustVoltage/v0.0.2";
   inputs.rustvoltage.inputs.nixpkgs.follows = "nixpkgs";
   ```

   Troque `v0.0.2` pela tag desejada (ou omita para seguir a branch `main`).
   Para desenvolver com uma cópia local, use `git+file:///caminho/para/RustVoltage`
   (evite `path:`, que copia também `target/` para o store).

2. Adicione o módulo à lista `modules` e ative o serviço:

   ```nix
   modules = [
     # ... módulos que você já tem ...
     inputs.rustvoltage.nixosModules.default
     { services.rustvoltage.enable = true; }
   ];
   ```

   Opções: `restoreOnBoot` (padrão `true`: reaplica o estado salvo ao iniciar e depois de cada resume),
   `allowWheelWithoutPassword` (padrão `false`) e `extraPolkitRules`.

3. Teste antes de gravar uma geração de boot:

   ```sh
   sudo nixos-rebuild test --flake /etc/nixos#<host>
   ```

   Se tudo estiver certo, grave com `sudo nixos-rebuild switch --flake /etc/nixos#<host>`.
   O rollback é o item anterior do menu de boot, ou `sudo nixos-rebuild switch --rollback`.

### Convivência com outros serviços

- **power-profiles-daemon**: o app usa a API dele para perfis de energia e não briga com ele.
- **TLP**: se `services.tlp.enable` estiver ativo, o módulo emite um aviso, porque os dois podem
  competir pelos mesmos controles. Escolha um deles.
- **Backlight do teclado**: o app lê e ajusta o LED do teclado pelo logind (como o `brightnessctl`),
  então convive com scripts de OSD que usam o mesmo caminho. Se o shell Noctalia estiver no `PATH`,
  o app também dispara o OSD dele.

## Licença

MIT. Veja [LICENSE](LICENSE). Os ícones Phosphor em `ui/icons/phosphor/` têm licença MIT própria (arquivo `LICENSE` na pasta).
