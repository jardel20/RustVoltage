{
  description = "RustVoltage — utilitário para notebooks Lenovo no Linux (estilo Lenovo Vantage)";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      lib = nixpkgs.lib;
      system = "x86_64-linux";

      pkgsFor =
        overlays:
        import nixpkgs {
          inherit system overlays;
        };

      pkgs = pkgsFor [ ];
    in
    {
      packages.${system} = rec {
        rustvoltage = pkgs.callPackage ./nix/package.nix { };
        default = rustvoltage;
      };

      apps.${system}.default = {
        type = "app";
        program = "${self.packages.${system}.default}/bin/rustvoltage";
        meta.description = "Abre a interface do RustVoltage";
      };

      devShells.${system}.default = import ./nix/devshell.nix { inherit pkgs; };

      # Overlay: adiciona `pkgs.rustvoltage` para quem quer o pacote no nixpkgs local.
      overlays.default = final: prev: {
        rustvoltage = final.callPackage ./nix/package.nix { };
      };

      nixosModules.default = import ./nix/module.nix;

      checks.${system} = {
        package = self.packages.${system}.default;
        fmt = self.packages.${system}.default.fmt;
        clippy = self.packages.${system}.default.clippy;
        vm-test = pkgs.callPackage ./nix/vm-test.nix { inherit self; };
      };

      formatter.${system} = pkgs.nixfmt;
    };
}
