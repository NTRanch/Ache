# ache-haptics: the programs this skill names, pinned. The comment after each package is the line that names it.
#
# Named by the skill but not supplied here:
#   the ache server: an estate server, installed on this estate only (SKILL.md)
{
  description = "ache-haptics: the environment this skill runs in";

  # One nixpkgs revision for every estate skill.
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/7a0f122f5090cf4c2ade2a13a0e229d4e19ba71f";

  outputs =
    { nixpkgs, ... }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      shell = pkgs.mkShellNoCC {
        packages = [
          pkgs.cargo # SKILL.md:261, SKILL.md:262
          pkgs.gcc # SKILL.md:261, SKILL.md:262
          pkgs.nix # SKILL.md:260, SKILL.md:263
          pkgs.pkg-config # SKILL.md:268
          pkgs.rustc # SKILL.md:261, SKILL.md:262
        ];
      };
    in
    {
      devShells.${system}.default = shell;

      # Fails unless every program above resolves.
      checks.${system}.default =
        pkgs.runCommandLocal "ache-haptics-tools" { inherit (shell) nativeBuildInputs; }
          ''
            for tool in cargo cc nix pkg-config rustc; do command -v "$tool" || exit 1; done
            touch "$out"
          '';
    };
}
