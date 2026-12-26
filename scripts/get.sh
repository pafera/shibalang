#!/bin/sh
# Download and install the released shibac on macOS or Linux.
#
#   curl -fsSL https://raw.githubusercontent.com/pafera/shibalang/main/scripts/get.sh | sh
#
# Options, as environment variables:
#   SHIBA_VERSION=0.2.4    a version other than the newest
#   SHIBA_INSTALL=<dir>    where to install; ~/.shiba/bin when unset
#   SHIBA_NO_PATH=1        leave the shell's startup file alone
#   SHIBA_BASE_URL=<url>   the folder that holds the download
#
# To uninstall, delete the folder and the line this adds to the startup file.
set -eu

say() { printf '%s\n' "$*"; }
die() { printf 'get.sh: %s\n' "$*" >&2; exit 1; }

# In a function, so that a download cut short runs nothing.
main() {
  repo=https://github.com/pafera/shibalang
  source="build from source: $repo#build-from-source"

  case $(uname -s) in
    Darwin) os=apple-darwin ;;
    Linux)
      os=unknown-linux-gnu
      if ldd --version 2>&1 | grep -qi musl; then
        die "there is no download for musl Linux; $source"
      fi
      ;;
    MINGW* | MSYS* | CYGWIN*) die "on Windows, use the installer from $repo/releases" ;;
    *) die "there is no download for $(uname -s); $source" ;;
  esac
  case $(uname -m) in
    arm64 | aarch64) arch=aarch64 ;;
    x86_64 | amd64) arch=x86_64 ;;
    *) die "there is no download for $(uname -m); $source" ;;
  esac
  # A shell under Rosetta reports x86_64 on an Apple chip.
  if [ "$os" = apple-darwin ] && [ "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" = 1 ]; then
    arch=aarch64
  fi
  [ "$arch-$os" != x86_64-apple-darwin ] || die "there is no download for Intel Macs; $source"
  for tool in curl tar; do
    command -v "$tool" >/dev/null 2>&1 || die "$tool is needed"
  done

  version=${SHIBA_VERSION:-}
  version=${version#v}
  if [ -z "$version" ]; then
    latest=$(curl -fsSL -o /dev/null -w '%{url_effective}' "$repo/releases/latest") ||
      die "could not reach $repo"
    case $latest in
      */tag/v*) version=${latest##*/tag/v} ;;
      *) die "there is no release yet; $source" ;;
    esac
  fi
  name=shibalang-$version-$arch-$os
  base=${SHIBA_BASE_URL:-$repo/releases/download/v$version}
  dest=${SHIBA_INSTALL:-$HOME/.shiba/bin}
  case $dest in /*) ;; *) dest=$PWD/$dest ;; esac
  # Only ever replace an earlier install.
  if [ -e "$dest" ] && [ ! -x "$dest/shibac" ] && [ -n "$(ls -A "$dest")" ]; then
    die "$dest is not empty and holds no shibac; set SHIBA_INSTALL to another folder"
  fi

  mkdir -p "$(dirname "$dest")"
  # Beside the destination, so that the last step is a rename.
  tmp=$(mktemp -d "$(dirname "$dest")/.shiba-install.XXXXXX")
  trap 'rm -rf "$tmp"' EXIT
  trap 'exit 1' INT TERM
  say "Downloading $name"
  curl -fL --progress-bar -o "$tmp/$name.tar.gz" "$base/$name.tar.gz" ||
    die "could not download $base/$name.tar.gz"
  curl -fsSL -o "$tmp/sha256" "$base/$name.tar.gz.sha256" || die "could not download the checksum"
  if command -v sha256sum >/dev/null 2>&1; then
    got=$(sha256sum "$tmp/$name.tar.gz")
  else
    got=$(shasum -a 256 "$tmp/$name.tar.gz")
  fi
  want=$(cat "$tmp/sha256")
  [ "${got%% *}" = "${want%% *}" ] || die "the download does not match its checksum"
  tar -xzf "$tmp/$name.tar.gz" -C "$tmp"
  "$tmp/$name/shibac" version >/dev/null || die "the downloaded shibac does not run on this system"

  if [ -e "$dest" ]; then
    mv "$dest" "$tmp/old"
  fi
  mv "$tmp/$name" "$dest"
  say "Installed $("$dest/shibac" version) in $dest"

  add_path
  if [ "$os" = apple-darwin ]; then
    xcode-select -p >/dev/null 2>&1 ||
      say "shibac links with Apple's command line tools. Install them with: xcode-select --install"
  else
    command -v cc >/dev/null 2>&1 ||
      say "shibac links with a C compiler, and there is none. On Debian and Ubuntu: sudo apt install build-essential"
    command -v bwrap >/dev/null 2>&1 ||
      say "shibac runs packages' build scripts in a bubblewrap sandbox, and there is none. On Debian and Ubuntu: sudo apt install bubblewrap"
  fi
}

add_path() {
  case ":$PATH:" in *":$dest:"*) return ;; esac
  # shellcheck disable=SC2016
  line="export PATH=\"$dest:\$PATH\""
  case ${SHELL##*/} in
    zsh) file=${ZDOTDIR:-$HOME}/.zshrc ;;
    bash) if [ "$os" = apple-darwin ]; then file=$HOME/.bash_profile; else file=$HOME/.bashrc; fi ;;
    fish)
      file=${XDG_CONFIG_HOME:-$HOME/.config}/fish/conf.d/shiba.fish
      line="fish_add_path \"$dest\""
      ;;
    *) file=$HOME/.profile ;;
  esac
  if [ -n "${SHIBA_NO_PATH:-}" ]; then
    say "Add it to your PATH: $line"
    return
  fi
  if ! grep -qsF "$line" "$file"; then
    mkdir -p "$(dirname "$file")"
    printf '\n# shibac\n%s\n' "$line" >>"$file"
    say "Added it to your PATH in $file"
  fi
  say "Open a new terminal, or run: $line"
}

main
