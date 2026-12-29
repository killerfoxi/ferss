{ pkgs, ... }:

{
  packages = [
    pkgs.cargo-edit
    pkgs.cargo-zigbuild
    pkgs.cmake
    pkgs.pkg-config
    pkgs.zig
  ];

  languages.rust = {
    enable = true;
    channel = "stable";
    targets = [ "x86_64-unknown-linux-musl" ];
    components = [
      "rustc"
      "cargo"
      "clippy"
      "rustfmt"
      "rust-analyzer"
      "rust-src"
    ];
  };

  tasks."ferss:build-alpine" = {
    description = "Build a static x86_64-unknown-linux-musl release binary for Alpine Linux";
    exec = ''
      cargo zigbuild --release --target x86_64-unknown-linux-musl --bin ferss
      bin="target/x86_64-unknown-linux-musl/release/ferss"
      ls -lh "$bin"
      printf 'Built %s\n' "$bin"
    '';
  };

  enterTest = ''
    cargo fmt --check
    cargo clippy --all-targets --all-features -- -D warnings
    cargo test
  '';
}
