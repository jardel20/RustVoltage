# Pacote RustVoltage: GUI (`rustvoltage`), helper privilegiado (`rustvoltage-helper`)
# e CLI (`rustvoltage-cli`), com os arquivos de integração do sistema (D-Bus,
# polkit, .desktop e ícone).
#
# Decisões:
# - Build offline com `cargoLock.lockFile`: o Cargo.lock do repositório fixa todas
#   as dependências, então não há `cargoHash` para manter. Não há dependências git
#   (conferido: nenhuma linha `source = "git+` no Cargo.lock).
# - Bibliotecas que winit/Slint carregam por `dlopen` (Wayland, xkbcommon, GL, Vulkan,
#   fontconfig) entram no RUNPATH do binário GUI via `patchelf --add-rpath`, em
#   `postFixup`. Preferi isso a `wrapProgram` com LD_LIBRARY_PATH porque o
#   LD_LIBRARY_PATH vazaria para processos filhos (xdg-open, por exemplo). O RUNPATH
#   vale só para o próprio binário. `/run/opengl-driver/lib` vem primeiro, para que o
#   driver de GPU do NixOS (inclusive NVIDIA) seja usado quando existir.
#   `postFixup` é necessário: o passo de fixup `shrink-rpath` do `fixupPhase` removeria
#   entradas que não aparecem em DT_NEEDED, como as de dlopen.
{
  lib,
  stdenv,
  rustPlatform,
  pkg-config,
  patchelf,
  dbus,
  fontconfig,
  freetype,
  wayland,
  libxkbcommon,
  libglvnd,
  vulkan-loader,
  libX11,
  libXcursor,
  libXi,
  libXrandr,
  smartmontools,
  clippy,
  rustfmt,
}:
let
  # Caminho do repositório (um nível acima de nix/). Só o que o build precisa entra
  # no store: target/, result e .direnv ficam de fora.
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../crates
      ../ui # build.rs de rv-app lê ../../ui; traduções e ícones também estão aqui
      (lib.fileset.maybeMissing ../dist)
    ];
  };

  # Bibliotecas carregadas por dlopen em runtime.
  runtimeLibs = [
    fontconfig
    freetype
    wayland
    libxkbcommon
    libglvnd
    vulkan-loader
    libX11
    libXcursor
    libXi
    libXrandr
  ];
in
rustPlatform.buildRustPackage (finalAttrs: {
  pname = "rustvoltage";
  # Versão única do workspace (Cargo.toml), para não manter duas fontes.
  version = (builtins.fromTOML (builtins.readFile ../Cargo.toml)).workspace.package.version;

  inherit src;

  cargoLock.lockFile = ../Cargo.lock;

  cargoBuildFlags = [ "--workspace" ];
  cargoTestFlags = [ "--workspace" ];

  # O hook de setup do cargo (buildRustPackage) exporta LIBSQLITE3_SYS_USE_PKG_CONFIG=1.
  # Com ele, libsqlite3-sys (rusqlite `bundled`) procura o SQLite pelo pkg-config e emite
  # `-lsqlite3` dinâmico; no sandbox o link falha com `cannot find -lsqlite3`. Desfazemos o
  # hook antes do build, para o SQLite embutido ser compilado e linkado estaticamente.
  # O hook roda no postPatch, então este preBuild (que também roda no clippy) vale depois dele.
  preBuild = ''
    export LIBSQLITE3_SYS_USE_PKG_CONFIG=0
  '';

  nativeBuildInputs = [
    pkg-config
    patchelf
  ];

  buildInputs = runtimeLibs;

  # Caminho absoluto do smartctl, lido com `option_env!("RV_SMARTCTL")` em rv-helper. O
  # helper (root) nunca procura programas no PATH quando o build o informa. smartmontools
  # entra no closure do pacote. O autoteste e a leitura de SMART usam só este binário.
  env.RV_SMARTCTL = "${smartmontools}/bin/smartctl";

  # Os testes de integração do helper (crates/rv-helper/tests/proxy_compat.rs) sobem um
  # dbus-daemon próprio em um socket temporário e procuram `dbus-daemon` no PATH. Não
  # precisam de hardware nem do barramento do sistema.
  nativeCheckInputs = [ dbus ];

  postInstall = ''
    # Arquivos de integração do sistema. Os caminhos de origem vêm de dist/.
    install -Dm644 ${src}/dist/applications/rustvoltage.desktop \
      $out/share/applications/rustvoltage.desktop
    install -Dm644 ${src}/ui/icons/app/rustvoltage.svg \
      $out/share/icons/hicolor/scalable/apps/rustvoltage.svg

    install -Dm644 ${src}/dist/dbus/org.rustvoltage.Helper.conf \
      $out/share/dbus-1/system.d/org.rustvoltage.Helper.conf
    install -Dm644 ${src}/dist/dbus/org.rustvoltage.Helper.service \
      $out/share/dbus-1/system-services/org.rustvoltage.Helper.service
    # O arquivo de ativação de dist/ aponta para /bin/false; trocamos pelo helper
    # da store. --replace-fail falha o build se o texto mudar.
    substituteInPlace $out/share/dbus-1/system-services/org.rustvoltage.Helper.service \
      --replace-fail "Exec=/bin/false" "Exec=$out/bin/rustvoltage-helper"

    install -Dm644 ${src}/dist/polkit/org.rustvoltage.policy \
      $out/share/polkit-1/actions/org.rustvoltage.policy
  '';

  # RUNPATH do binário GUI: as bibliotecas de runtime resolvem dentro da store, e
  # /run/opengl-driver/lib (driver de GPU do NixOS) vem antes.
  postFixup = ''
    patchelf --add-rpath "/run/opengl-driver/lib:${lib.makeLibraryPath runtimeLibs}" \
      $out/bin/rustvoltage
  '';

  passthru = {
    # Verificação de clippy offline, reaproveitando as dependências vendorizadas.
    # Sem -D warnings: o código ainda está em andamento.
    clippy = finalAttrs.finalPackage.overrideAttrs (old: {
      nativeBuildInputs = old.nativeBuildInputs ++ [ clippy ];
      buildPhase = ''
        runHook preBuild
        cargo clippy --workspace --all-targets --offline
        runHook postBuild
      '';
      installPhase = "touch $out";
      doCheck = false;
      postInstall = "";
      postFixup = "";
    });
    fmt = stdenv.mkDerivation {
      pname = "rustvoltage-fmt";
      version = finalAttrs.version;
      src = ../crates;
      nativeBuildInputs = [ rustfmt ];
      dontBuild = true;
      doCheck = false;
      installPhase = ''
        find . -name '*.rs' -print0 | xargs -0 rustfmt --check --edition 2024
        touch $out
      '';
    };
  };

  meta = {
    description = "Utilitário para notebooks Lenovo no Linux (estilo Lenovo Vantage)";
    license = lib.licenses.mit;
    mainProgram = "rustvoltage";
    platforms = lib.platforms.linux;
  };
})
