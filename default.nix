{ pkgs ? import <nixpkgs> {} }:

pkgs.pkgsStatic.rustPlatform.buildRustPackage {
  pname = "chaster-bedtime";
  version = "0.3.0";
  src = pkgs.lib.fileset.toSource {
    root = ./.;
    fileset = pkgs.lib.fileset.unions [ ./Cargo.toml ./Cargo.lock ./src ./web ];
  };
  cargoLock.lockFile = ./Cargo.lock;
}
