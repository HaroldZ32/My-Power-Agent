#!/bin/sh
# The same entry point works from a release archive, checkout or curl | sh.
set -eu

die() { printf 'install.sh: %s\n' "$*" >&2; exit 1; }

install_message() {
  case "${MPA_LANG:-${LC_ALL:-${LC_MESSAGES:-${LANG:-}}}}" in
    [zZ][hH]|[zZ][hH][_.@-]*) printf '%s\n' "$2" ;;
    *) printf '%s\n' "$1" ;;
  esac
}

usage() {
  cat <<'HELP'
My-Power-Agent
  ./install.sh                     Download and verify the prebuilt release
  ./mpa install                    Offline installation from an unpacked release
  ./install.sh --check-only        Read-only check (--check, --env-check)
  ./install.sh --from-source       Developer build with Cargo and a C compiler
  ./install.sh --skip-build        Use local target/release binaries

  --prefix DIR                     Default $PREFIX or $HOME/.local
  --bin-dir DIR                    Default $BIN_DIR or <prefix>/bin
  --harnesses LIST                 Optional daily plugins (all, none, or dsh,codex,agy,pi)
  --plugins LIST, --plugin LIST    Aliases for --harnesses
  --no-plugins, --skip-plugins     Leave personal configuration alone
  --no-restart                     Leave a running daemon on its current version
  --interactive                    Choose daily plugins by number
  --yes, -y, --non-interactive     Configure all detected daily plugins
HELP
}

check_only() {
  for tool in curl tar git node dsh codex agy pi; do
    case "$tool" in
      codex) location=${MPA_CODEX_BIN:-} ;;
      dsh) location=${MPA_DSH_BIN:-} ;;
      agy) location=${MPA_AGY_BIN:-} ;;
      pi) location=${MPA_PI_BIN:-} ;;
      *) location= ;;
    esac
    location=${location:-$(command -v "$tool" || true)}
    if [ -f "$location" ] && [ -x "$location" ]; then
      printf '[x] %s found (%s)\n' "$tool" "$location"
    else
      printf '[ ] %s not found\n' "$tool"
    fi
  done
  echo 'Linux x86_64 release includes Git and Node. AI clients are installed separately. No Rust, python3 or jq required.'
}

download() {
  asset="agent-channel-$(uname -s)-$(uname -m).tar.gz"
  base=${MPA_RELEASE_URL:-https://github.com/HaroldZ32/My-Power-Agent/releases/latest/download}
  case "$base" in https://*|file://*) ;; *) die 'MPA_RELEASE_URL must use HTTPS or file://' ;; esac
  tmp=$(mktemp -d "${TMPDIR:-/tmp}/mpa.XXXXXXXX")
  trap 'rm -rf "$tmp"' EXIT
  trap 'exit 1' HUP INT TERM
  install_message "Downloading $asset" "正在下载 $asset" >&2
  for file in "$asset.sha256" "$asset"; do
    curl --proto '=https,file' --proto-redir '=https' -fsSL --retry 2 "$base/$file" -o "$tmp/$file" ||
      die "$(install_message "Download failed. Check your connection and the release for $asset, or run ./mpa install from the unpacked archive." \
        "下载失败。请检查网络和发布页是否有 $asset，或在完整发布包解压目录运行 ./mpa install")"
  done
  read -r expected ignored < "$tmp/$asset.sha256"
  if command -v sha256sum >/dev/null 2>&1; then
    actual=$(sha256sum "$tmp/$asset")
  else
    actual=$(shasum -a 256 "$tmp/$asset")
  fi
  [ "${actual%% *}" = "$expected" ] || die "$(install_message 'SHA-256 mismatch. Installation stopped.' 'SHA-256 不匹配，已停止安装')"
  tar -xzf "$tmp/$asset" -C "$tmp"
  "$tmp/mpa" install "$@"
}

main() {
  mode=download
  for arg in "$@"; do
    case "$arg" in
      --help|-h) usage; return ;;
      --check-only|--env-check|--check) check_only; return ;;
      --from-source) mode=build ;;
      --skip-build) mode=local ;;
    esac
  done
  case "$0" in
    */install.sh|install.sh)
      root=$(cd "$(dirname "$0")" && pwd)
      if [ -x "$root/mpa" ] && [ ! -f "$root/Cargo.toml" ]; then
        exec "$root/mpa" install "$@"
      fi ;;
    *) root= ;;
  esac
  if [ "$mode" = download ]; then
    if [ -n "$root" ] && [ -f "$root/Cargo.toml" ]; then
      install_message 'Installing the published release. To install local changes, run ./install.sh --from-source' \
        '当前安装的是已发布版本。要安装本地源码改动，请运行 ./install.sh --from-source' >&2
    fi
    download "$@"
    return
  fi
  [ -n "$root" ] || die 'Local builds need a source checkout'
  if [ "$mode" = build ]; then
    command -v cargo >/dev/null || die 'missing cargo/rustc for --from-source. Omit this flag for a prebuilt release.'
    (cd "$root" && cargo build --release --locked --bins)
  fi
  target=${CARGO_TARGET_DIR:-target}
  case "$target" in /*) ;; *) target="$root/$target" ;; esac
  [ -x "$target/release/mpa" ] || die 'missing target/release/mpa. Run ./install.sh for a prebuilt release.'
  exec "$target/release/mpa" install --interactive "$@"
}

main "$@"
