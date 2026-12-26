{ pkgs, ... }:

{
  packages = [
    pkgs.git
    pkgs.pkg-config
  ];

  languages.rust = {
    enable = true;
    channel = "stable";
    components = [
      "rustc"
      "cargo"
      "clippy"
      "rustfmt"
      "rust-analyzer"
      "rust-src"
    ];
  };

  enterTest = ''
    cargo fmt --check
    cargo clippy --all-targets --all-features -- -D warnings
    cargo test
  '';
}
