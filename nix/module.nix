# Módulo NixOS do RustVoltage: `services.rustvoltage.enable = true;`
#
# Instala o pacote (app, helper e CLI) no sistema, registra o nome do helper no D-Bus
# do sistema, libera a política polkit e define o serviço `rustvoltage-helper`.
#
# Como cada peça chega ao sistema:
# - D-Bus: `services.dbus.packages` lê `share/dbus-1/system.d` (quem pode possuir e
#   chamar `org.rustvoltage.Helper`) e `share/dbus-1/system-services` (ativação sob
#   demanda, que aponta para `SystemdService=rustvoltage-helper.service`).
# - polkit: `share/polkit-1` está em `environment.pathsToLink` (conferido em
#   nixos/modules/config/system-path.nix do nixpkgs fixado). Então basta o pacote estar
#   em `environment.systemPackages`, e o polkit lê `/run/current-system/sw/share/polkit-1/actions`.
# - Resume: o próprio helper reaplica o estado ao receber PrepareForSleep, então o
#   módulo não precisa de powerManagement.resumeCommands.
# - Serviço: definido aqui, não via `systemd.packages`, para que exista uma única
#   definição do unit.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.rustvoltage;

  wheelRule = ''
    // services.rustvoltage.allowWheelWithoutPassword: membros do grupo wheel
    // ativos e locais usam as ações org.rustvoltage.* sem senha.
    polkit.addRule(function (action, subject) {
      if (action.id.indexOf("org.rustvoltage.") === 0
          && subject.isInGroup("wheel")
          && subject.local
          && subject.active) {
        return polkit.Result.YES;
      }
    });
  '';
in
{
  options.services.rustvoltage = {
    enable = lib.mkEnableOption "RustVoltage, utilitário estilo Lenovo Vantage para notebooks Lenovo";

    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.callPackage ./package.nix { };
      defaultText = lib.literalExpression "pkgs.callPackage ./package.nix { }";
      description = "Pacote do RustVoltage (GUI, helper e CLI).";
    };

    restoreOnBoot = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        Inicia o helper no boot (`multi-user.target`), para que ele reaplique o estado
        salvo logo após o login. Com `false`, o helper só sobe quando alguém chama o
        barramento (ativação sob demanda pelo D-Bus); o estado é reaplicado nesse
        momento. O helper reaplica o estado também depois de cada resume, por conta
        própria (ouve `PrepareForSleep` do logind).
      '';
    };

    allowWheelWithoutPassword = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = ''
        Libera as ações `org.rustvoltage.*` sem senha para usuários do grupo `wheel`
        que estão ativos e logados localmente. Desligado por padrão: as escritas em
        sysfs são privilegiadas e, sem essa opção, o polkit pede autenticação.
      '';
    };

    extraPolkitRules = lib.mkOption {
      type = lib.types.lines;
      default = "";
      example = ''
        polkit.addRule(function (action, subject) {
          if (action.id == "org.rustvoltage.devices" && subject.user == "alice") {
            return polkit.Result.YES;
          }
        });
      '';
      description = "Regras JavaScript do polkit adicionais, copiadas para o arquivo de regras do NixOS.";
    };
  };

  config = lib.mkIf cfg.enable {
    warnings = lib.optional config.services.tlp.enable ''
      services.rustvoltage: `services.tlp` está ativo. O TLP também controla a carga e
      os perfis de energia; o RustVoltage não briga com ele, mas as duas configurações
      podem se sobrepor. Desative um dos dois para evitar conflitos.
    '';

    environment.systemPackages = [ cfg.package ];

    services.dbus.enable = true;
    services.dbus.packages = [ cfg.package ];

    security.polkit.enable = true;
    security.polkit.extraConfig = lib.mkMerge [
      (lib.mkIf cfg.allowWheelWithoutPassword wheelRule)
      cfg.extraPolkitRules
    ];

    systemd.services.rustvoltage-helper = {
      description = "RustVoltage: helper privilegiado (escrita em sysfs via D-Bus)";
      documentation = [ "file://${cfg.package}/share/dbus-1/system-services/org.rustvoltage.Helper.service" ];
      wantedBy = lib.optional cfg.restoreOnBoot "multi-user.target";
      after = [ "dbus.service" ];

      serviceConfig = {
        Type = "dbus";
        BusName = "org.rustvoltage.Helper";
        ExecStart = "${cfg.package}/bin/rustvoltage-helper";
        StateDirectory = "rustvoltage";
        StateDirectoryMode = "0700";
        Restart = "on-failure";
        RestartSec = 2;

        # Endurecimento. ProtectSystem=strict mantém /sys gravável (ele é excluído do
        # "somente leitura"). ProtectKernelTunables NÃO é usado: ele deixaria /sys
        # somente leitura e impediria as escritas que são o objetivo do helper.
        ProtectSystem = "strict";
        ProtectHome = true;
        PrivateTmp = true;
        NoNewPrivileges = true;
        PrivateNetwork = true;
        RestrictAddressFamilies = [ "AF_UNIX" ];
        LockPersonality = true;
        MemoryDenyWriteExecute = true;
        SystemCallArchitectures = "native";
        # Root é dono dos arquivos sysfs de ideapad_acpi, cpufreq e intel_pstate, então não
        # precisa de CAP_DAC_OVERRIDE. Os dois capacidades abaixo são os mínimos para o
        # Hardware Scan:
        # - CAP_SYS_ADMIN: o kernel exige para comandos NVMe de administração (log SMART e
        #   autoteste) via ioctl, ver `nvme_cmd_allowed` em drivers/nvme/host/ioctl.c.
        # - CAP_SYS_RAWIO: SG_IO, usado pelo smartctl em discos SATA.
        # A leitura bruta do disco (O_DIRECT, só leitura) não precisa de capacidade.
        CapabilityBoundingSet = [
          "CAP_SYS_ADMIN"
          "CAP_SYS_RAWIO"
        ];
        AmbientCapabilities = "";
        # smartctl e a leitura bruta precisam enxergar /dev (nós dos discos e NVMe).
        PrivateDevices = false;
        # O teste de memória tenta `mlock` de até o teto configurado (512 MiB por padrão).
        # Dar o limite de memória travada ao serviço é menos privilégio que CAP_IPC_LOCK.
        LimitMEMLOCK = "1G";
        ProtectKernelModules = true;
        ProtectKernelLogs = true;
        ProtectControlGroups = true;
        ProtectClock = true;
        ProtectHostname = true;
        RestrictNamespaces = true;
        RestrictRealtime = true;
        RestrictSUIDSGID = true;
      };
    };
  };
}
