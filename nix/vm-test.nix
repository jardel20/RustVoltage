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
    import json

    machine.wait_for_unit("dbus.service")
    machine.wait_for_unit("rustvoltage-helper.service")

    # O helper precisa exportar a interface versionada no objeto padrão.
    machine.wait_until_succeeds(
        "busctl --system introspect org.rustvoltage.Helper /org/rustvoltage/Helper"
        " | grep -q org.rustvoltage.Helper1"
    )

    # A CLI instalada pelo módulo precisa rodar sem erro.
    machine.succeed("rustvoltage-cli --help")

    # Hardware Scan: LastDiagnostics e SsdHealth respondem JSON. A VM tem disco virtio, e o
    # smartctl pode não ler esse dispositivo; nesse caso o erro vem por disco, sem derrubar
    # a chamada (e SsdHealth não pede polkit, então funciona sem sessão).
    def chamada(metodo):
        saida = machine.succeed(
            "busctl --system --json=short call org.rustvoltage.Helper"
            " /org/rustvoltage/Helper org.rustvoltage.Helper1 " + metodo
        )
        # `busctl --json=short` devolve {"type": ..., "data": [valor]}: o retorno é o primeiro.
        return json.loads(json.loads(saida)["data"][0])

    ultimos = chamada("LastDiagnostics")
    assert isinstance(ultimos, dict), ultimos
    saude = chamada("SsdHealth")
    assert isinstance(saude["devices"], list), saude
    for disco in saude["devices"]:
        assert "device" in disco, disco
  '';
}
