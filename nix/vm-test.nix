# Teste de VM NixOS: liga o módulo `services.rustvoltage` e verifica se o helper sobe
# no barramento de sistema com a interface pública e se a CLI roda.
#
# A VM não tem hardware Lenovo: a propriedade `Capabilities` do helper fica vazia.
# Isso é o esperado, então o teste não a verifica. Escritas reais em sysfs também não
# são testadas aqui (faltam ideapad_acpi e cpufreq); só o contrato D-Bus e o unit.
{ pkgs, self }:
pkgs.testers.runNixOSTest {
  name = "rustvoltage";

  nodes.machine =
    { ... }:
    {
      imports = [ self.nixosModules.default ];

      services.rustvoltage.enable = true;
      virtualisation.memorySize = 1024;
    };

  testScript = ''
    machine.wait_for_unit("dbus.service")
    machine.wait_for_unit("rustvoltage-helper.service")

    # O helper precisa exportar a interface versionada no objeto padrão.
    machine.wait_until_succeeds(
        "busctl --system introspect org.rustvoltage.Helper /org/rustvoltage/Helper"
        " | grep -q org.rustvoltage.Helper1"
    )

    # A CLI instalada pelo módulo precisa rodar sem erro.
    machine.succeed("rustvoltage-cli --help")
  '';
}
