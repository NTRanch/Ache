# local-ache: the programs this skill names, pinned. The comment after each package is the line that names it.
#
# Named by the skill but not supplied here:
#   /opt/ache/bin/ache: installed on this estate only (SKILL.md:533)
#   /opt/ache/bin/ache-gui: installed on this estate only (SKILL.md:537)
{
  description = "local-ache: the environment this skill runs in";

  # One nixpkgs revision for every estate skill.
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/efdebbee251d09c87c475cbae68acb32e5dee5ec";

  outputs =
    { nixpkgs, ... }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      shell = pkgs.mkShellNoCC {
        packages = [
          pkgs.cargo # SKILL.md:386, SKILL.md:387, SKILL.md:406
          pkgs.gcc # SKILL.md:386, SKILL.md:387, SKILL.md:406
          pkgs.nix # SKILL.md:508, SKILL.md:511
          pkgs.pkg-config # SKILL.md:516
          pkgs.rustc # SKILL.md:386, SKILL.md:387, SKILL.md:406
        ];
      };
    in
    {
      devShells.${system}.default = shell;

      # Fails unless every program above resolves.
      checks.${system}.default =
        pkgs.runCommandLocal "local-ache-tools" { inherit (shell) nativeBuildInputs; }
          ''
            for tool in cargo cc nix pkg-config rustc; do command -v "$tool" || exit 1; done
            touch "$out"
          '';
    };
}
