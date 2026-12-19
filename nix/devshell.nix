{ pkgs }:
let
  # Bibliotecas que o winit/Slint carregam com dlopen em runtime.
  runtimeLibs = with pkgs; [ wayland libxkbcommon libglvnd vulkan-loader fontconfig freetype libX11 libXcursor libXi libXrandr ];
in
pkgs.mkShell {
  name = "rustvoltage";
  packages = with pkgs; [ rustc cargo clippy rustfmt rust-analyzer pkg-config ];
  buildInputs = runtimeLibs;
  RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
  shellHook = ''
    export LD_LIBRARY_PATH="/run/opengl-driver/lib:${pkgs.lib.makeLibraryPath runtimeLibs}''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
  '';
}
