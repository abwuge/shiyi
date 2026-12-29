#!/usr/bin/env sh
set -eu

REPO="${SHIYI_REPO:-abwuge/shiyi}"
VERSION="${SHIYI_VERSION:-}"
BIN_DIR="${SHIYI_BIN_DIR:-$HOME/.local/bin}"
CONFIG_DIR="${SHIYI_CONFIG_DIR:-$HOME/.config/shiyi}"
LIBC="${SHIYI_LIBC:-auto}"
CLIENT=""
URL=""
TOKEN=""
NAMESPACE="default"
URL_SET=0
TOKEN_SET=0
NAMESPACE_SET=0
SAVED_URL=""
SAVED_TOKEN=""
SAVED_NAMESPACE=""
SAVED_DB=""
SAVED_TIMEOUT_MS=""
LOCAL_MODE=0
LOCAL_MODE_SET=0
INIT_SERVER=0
DOCKER_MODE=0
INSTALLED_BIN=0
CLIENT_BIN_UPDATED=0
SERVER_BIN_UPDATED=0
DOCKER_UPDATED=0
FORCE=0

usage() {
  cat <<'EOF'
Install Shiyi binaries and optionally configure a client or server.

Usage:
  install.sh [options]

Options:
  --version <tag>           Release tag to install (default: latest release, including pre-releases)
  --bin-dir <dir>           Destination directory for binaries (default: ~/.local/bin)
  --libc <auto|gnu|musl>    Linux C library variant (default: auto; prefers musl on musl or glibc < 2.35)
  --client <name>           Configure hook client: antigravity | codex
  --url <url>               Remote shiyid server URL (reuses saved ~/.config/shiyi/client.json if omitted)
  --token <token>           Bearer API token for remote shiyid server (persisted and reused for matching URL)
  --namespace <ns>          Memory namespace (default: saved namespace or default)
  --local                   Configure local embedded SQLite mode (~/.config/shiyi/shiyi.db)
  --server                  Install/upgrade shiyid server (native binary, or Docker Compose if compose.yaml exists)
  --docker                  Deploy/upgrade shiyid via Docker Compose in ~/.config/shiyi/compose.yaml (implies --server)
  --force                   Force reinstall even if already up to date, and overwrite existing Codex hooks.json
  -h, --help                Show this help message
EOF
}

die() {
  printf 'shiyi install error: %s\n' "$1" >&2
  exit 1
}

need_cmd() {
  command -v "$1" >/dev/null 2>&1 || die "Required command not found: $1"
}

json_escape() {
  printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g'
}

strip_trailing_slashes() {
  printf '%s' "$1" | sed 's:/*$::'
}

sh_single_quote_escape() {
  printf '%s' "$1" | sed "s/'/'\\\\''/g"
}

normalize_ver() {
  v="${1#v}"
  printf '%s' "${v%%-*}"
}

ver_lt() {
  a="$(normalize_ver "$1")"
  b="$(normalize_ver "$2")"
  awk -v a="$a" -v b="$b" 'BEGIN {
    na = split(a, pa, ".")
    nb = split(b, pb, ".")
    n = (na > nb ? na : nb)
    for (i = 1; i <= n; i++) {
      va = (i <= na ? pa[i] + 0 : 0)
      vb = (i <= nb ? pb[i] + 0 : 0)
      if (va < vb) exit 0
      if (va > vb) exit 1
    }
    exit 1
  }'
}

ver_ge() {
  ! ver_lt "$1" "$2"
}

is_version_up_to_date() {
  cur_ver="$1"
  target_tag_ver="$2"
  [ -n "$cur_ver" ] || return 1
  if [ "$cur_ver" = "$target_tag_ver" ]; then
    return 0
  fi
  if [ -z "$VERSION" ] && ver_lt "$target_tag_ver" "$cur_ver"; then
    return 0
  fi
  return 1
}

detect_binary_version() {
  bin_path="$1"
  [ -x "$bin_path" ] || return 0
  v="$("$bin_path" --version 2>/dev/null | awk '{print $2}' | head -n 1 || true)"
  v="${v#v}"
  if [ -n "$v" ] && [ "$v" != "0.0.0-dev" ]; then
    printf '%s' "$v"
  fi
}

detect_binary_mode() {
  bin_path="$1"
  [ -x "$bin_path" ] || return 0
  out="$("$bin_path" --version 2>/dev/null | head -n 1 || true)"
  case "$out" in
    *"(local)"*)  printf 'local' ;;
    *"(remote)"*) printf 'remote' ;;
  esac
}

detect_docker_version() {
  compose_path="${CONFIG_DIR}/compose.yaml"
  [ -f "$compose_path" ] || return 0
  command -v docker >/dev/null 2>&1 || return 0
  v="$( (cd "$CONFIG_DIR" && docker compose exec -T shiyid /usr/local/bin/shiyid --version 2>/dev/null) | awk '{print $2}' | head -n 1 || true)"
  v="${v#v}"
  if [ -n "$v" ] && [ "$v" != "0.0.0-dev" ]; then
    printf '%s' "$v"
  fi
}

need_client_binary() {
  if [ "$INIT_SERVER" -eq 1 ] && [ -z "$CLIENT" ] && [ -z "$URL" ] && [ "$LOCAL_MODE" -eq 0 ]; then
    return 1
  fi
  return 0
}

detect_installed_version() {
  if need_client_binary; then
    v="$(detect_binary_version "${BIN_DIR}/shiyi")"
    if [ -n "$v" ]; then
      printf '%s' "$v"
      return 0
    fi
  fi
  if [ "$INIT_SERVER" -eq 1 ] && [ "$DOCKER_MODE" -eq 0 ]; then
    v="$(detect_binary_version "${BIN_DIR}/shiyid")"
    if [ -n "$v" ]; then
      printf '%s' "$v"
      return 0
    fi
  elif [ "$INIT_SERVER" -eq 1 ] && [ "$DOCKER_MODE" -eq 1 ]; then
    v="$(detect_docker_version)"
    if [ -n "$v" ]; then
      printf '%s' "$v"
      return 0
    fi
  else
    v="$(detect_binary_version "${BIN_DIR}/shiyid")"
    if [ -n "$v" ]; then
      printf '%s' "$v"
      return 0
    fi
  fi
  ver_file="${CONFIG_DIR}/installed-version"
  if [ -f "$ver_file" ]; then
    v="$(tr -d ' \t\r\n' < "$ver_file")"
    v="${v#v}"
    if [ -n "$v" ]; then
      printf '%s' "$v"
      return 0
    fi
  fi
  return 0
}

record_installed_version() {
  ver="${1#v}"
  [ -n "$ver" ] || return 0
  mkdir -p "$CONFIG_DIR"
  printf '%s\n' "$ver" > "${CONFIG_DIR}/installed-version"
}

files_equal() {
  if command -v cmp >/dev/null 2>&1; then
    cmp -s "$1" "$2"
  elif command -v diff >/dev/null 2>&1; then
    diff -q "$1" "$2" >/dev/null 2>&1
  else
    return 1
  fi
}

write_if_changed() {
  dest="$1"
  src="$2"
  if [ -f "$dest" ] && files_equal "$src" "$dest"; then
    return 1
  fi
  mkdir -p "$(dirname "$dest")"
  cp "$src" "$dest"
  return 0
}

resolve_local_migrations_dir() {
  if [ -n "${SHIYI_MIGRATIONS_DIR:-}" ] && [ -f "${SHIYI_MIGRATIONS_DIR}/manifest.txt" ]; then
    printf '%s' "$SHIYI_MIGRATIONS_DIR"
    return 0
  fi
  if [ -f "$0" ]; then
    script_dir="$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)"
    if [ -f "${script_dir}/../migrations/manifest.txt" ]; then
      printf '%s' "${script_dir}/../migrations"
      return 0
    fi
  fi
  return 1
}

fetch_migration_file() {
  tag="$1"
  rel_path="$2"
  dest="$3"
  local_dir="$(resolve_local_migrations_dir || true)"
  if [ -n "$local_dir" ] && [ -f "${local_dir}/${rel_path}" ]; then
    cp "${local_dir}/${rel_path}" "$dest"
    return 0
  fi
  ref="${SHIYI_REF:-$tag}"
  curl -fsSL "https://raw.githubusercontent.com/${REPO}/${ref}/migrations/${rel_path}" -o "$dest" 2>/dev/null
}

relay_to_stop() {
  stop_tag="$1"
  hop_depth="${SHIYI_HOP_DEPTH:-0}"
  if [ "$hop_depth" -ge 10 ]; then
    die "Upgrade stop hop limit exceeded while relaying to ${stop_tag}"
  fi
  next_depth="$((hop_depth + 1))"
  printf 'Upgrading through required stop %s before continuing...\n' "$stop_tag"
  if [ -n "${SHIYI_RELAY_SCRIPT:-}" ]; then
    SHIYI_REPO="$REPO" \
    SHIYI_BIN_DIR="$BIN_DIR" \
    SHIYI_CONFIG_DIR="$CONFIG_DIR" \
    SHIYI_LIBC="$LIBC" \
    SHIYI_HOP_DEPTH="$next_depth" \
    SHIYI_SKIP_PATH_NOTE=1 \
      sh "$SHIYI_RELAY_SCRIPT" --version "$stop_tag"
    return 0
  fi
  stop_script="${TMP_DIR}/install-${stop_tag}.sh"
  curl -fsSL "https://raw.githubusercontent.com/${REPO}/${stop_tag}/scripts/install.sh" -o "$stop_script" \
    || die "Failed to download installer for upgrade stop ${stop_tag}"
  SHIYI_REPO="$REPO" \
  SHIYI_BIN_DIR="$BIN_DIR" \
  SHIYI_CONFIG_DIR="$CONFIG_DIR" \
  SHIYI_LIBC="$LIBC" \
  SHIYI_HOP_DEPTH="$next_depth" \
  SHIYI_SKIP_PATH_NOTE=1 \
    sh "$stop_script" --version "$stop_tag"
}

run_upgrade_stops() {
  manifest="$1"
  from_ver="$2"
  to_ver="$3"
  [ -f "$manifest" ] || return 0
  while read -r kind a b _rest; do
    case "$kind" in
      ''|'#'*) continue ;;
      stop)
        epoch_ver="$a"
        stop_tag="$b"
        stop_ver="$(normalize_ver "$stop_tag")"
        if ver_lt "$from_ver" "$stop_ver" && ver_ge "$to_ver" "$epoch_ver"; then
          relay_to_stop "$stop_tag"
          from_ver="$(detect_installed_version)"
          if [ -z "$from_ver" ] || ver_lt "$from_ver" "$stop_ver"; then
            die "Upgrade stop ${stop_tag} did not advance installed version (current: ${from_ver:-unknown})"
          fi
        fi
        ;;
    esac
  done < "$manifest"
}

run_migrations() {
  manifest="$1"
  tag="$2"
  from_ver="$3"
  to_ver="$4"
  [ -f "$manifest" ] || return 0
  while read -r kind mig_ver _rest; do
    case "$kind" in
      ''|'#'*) continue ;;
      migrate)
        if ver_lt "$from_ver" "$mig_ver" && ver_ge "$to_ver" "$mig_ver"; then
          mig_script="${TMP_DIR}/migrate-${mig_ver}.sh"
          if fetch_migration_file "$tag" "${mig_ver}/migrate.sh" "$mig_script"; then
            printf 'Running compatibility migration %s (%s -> %s)...\n' "$mig_ver" "$from_ver" "$to_ver"
            SHIYI_BIN_DIR="$BIN_DIR" \
            SHIYI_CONFIG_DIR="$CONFIG_DIR" \
            SHIYI_FROM_VERSION="$from_ver" \
            SHIYI_TO_VERSION="$to_ver" \
              sh "$mig_script"
          else
            die "Migration script migrations/${mig_ver}/migrate.sh not found for ${tag}"
          fi
        fi
        ;;
    esac
  done < "$manifest"
}

read_json_string() {
  file="$1"
  key="$2"
  [ -f "$file" ] || return 0
  awk -v k="$key" '
    BEGIN { buf = "" }
    { buf = buf $0 "\n" }
    END {
      pat = "\"" k "\"[[:space:]]*:[[:space:]]*\""
      if (match(buf, pat)) {
        rest = substr(buf, RSTART + RLENGTH)
        out = ""
        i = 1
        len = length(rest)
        while (i <= len) {
          c = substr(rest, i, 1)
          if (c == "\\") {
            if (i + 1 <= len) {
              n = substr(rest, i + 1, 1)
              if (n == "\"" || n == "\\" || n == "/") out = out n
              else if (n == "n") out = out "\n"
              else if (n == "r") out = out "\r"
              else if (n == "t") out = out "\t"
              else out = out "\\" n
              i += 2
              continue
            }
          }
          if (c == "\"") break
          out = out c
          i++
        }
        printf "%s", out
      }
    }
  ' "$file"
}

read_json_uint() {
  file="$1"
  key="$2"
  [ -f "$file" ] || return 0
  awk -v k="$key" '
    BEGIN { buf = "" }
    { buf = buf $0 "\n" }
    END {
      pat = "\"" k "\"[[:space:]]*:[[:space:]]*[0-9]+"
      if (match(buf, pat)) {
        seg = substr(buf, RSTART, RLENGTH)
        sub(/^.*:[[:space:]]*/, "", seg)
        printf "%s", seg
      }
    }
  ' "$file"
}

parse_args() {
  while [ $# -gt 0 ]; do
    case "$1" in
      --version)
        [ $# -ge 2 ] || die "--version requires a value"
        VERSION="$2"
        shift 2
        ;;
      --bin-dir)
        [ $# -ge 2 ] || die "--bin-dir requires a value"
        BIN_DIR="$2"
        shift 2
        ;;
      --libc)
        [ $# -ge 2 ] || die "--libc requires a value (auto, gnu, or musl)"
        LIBC="$2"
        shift 2
        ;;
      --client)
        [ $# -ge 2 ] || die "--client requires a value (antigravity or codex)"
        CLIENT="$2"
        shift 2
        ;;
      --url)
        [ $# -ge 2 ] || die "--url requires a value"
        URL="$2"
        URL_SET=1
        shift 2
        ;;
      --token)
        [ $# -ge 2 ] || die "--token requires a value"
        TOKEN="$2"
        TOKEN_SET=1
        shift 2
        ;;
      --namespace)
        [ $# -ge 2 ] || die "--namespace requires a value"
        NAMESPACE="$2"
        NAMESPACE_SET=1
        shift 2
        ;;
      --local)
        LOCAL_MODE=1
        LOCAL_MODE_SET=1
        shift
        ;;
      --server)
        INIT_SERVER=1
        shift
        ;;
      --docker)
        INIT_SERVER=1
        DOCKER_MODE=1
        shift
        ;;
      --force)
        FORCE=1
        shift
        ;;
      -h|--help)
        usage
        exit 0
        ;;
      *)
        die "Unknown option: $1 (run with --help for usage)"
        ;;
    esac
  done

  if [ "$LIBC" != "auto" ] && [ "$LIBC" != "gnu" ] && [ "$LIBC" != "musl" ]; then
    die "Unsupported --libc '${LIBC}'; expected 'auto', 'gnu', or 'musl'"
  fi
  if [ -n "$CLIENT" ] && [ "$CLIENT" != "antigravity" ] && [ "$CLIENT" != "codex" ]; then
    die "Unsupported --client '${CLIENT}'; expected 'antigravity' or 'codex'"
  fi
  if [ "$LOCAL_MODE" -eq 1 ] && [ "$URL_SET" -eq 1 ]; then
    die "Use either --local or --url, not both"
  fi
  if [ "$LOCAL_MODE" -eq 0 ]; then
    if [ "$URL_SET" -eq 0 ] && [ -n "${SHIYI_URL:-}" ]; then
      URL="$SHIYI_URL"
    fi
    if [ "$TOKEN_SET" -eq 0 ] && [ -n "${SHIYI_TOKEN:-}" ]; then
      TOKEN="$SHIYI_TOKEN"
    fi
  fi
  if [ "$NAMESPACE_SET" -eq 0 ] && [ -n "${SHIYI_NAMESPACE:-}" ]; then
    NAMESPACE="$SHIYI_NAMESPACE"
    NAMESPACE_SET=1
  fi
}

load_saved_client_config() {
  cfg_path="${CONFIG_DIR}/client.json"
  [ -f "$cfg_path" ] || return 0

  SAVED_URL="$(read_json_string "$cfg_path" url)"
  SAVED_TOKEN="$(read_json_string "$cfg_path" token)"
  SAVED_NAMESPACE="$(read_json_string "$cfg_path" namespace)"
  SAVED_DB="$(read_json_string "$cfg_path" db_path)"
  SAVED_TIMEOUT_MS="$(read_json_uint "$cfg_path" resolve_timeout_ms)"

  if [ "$NAMESPACE_SET" -eq 0 ] && [ -n "$SAVED_NAMESPACE" ]; then
    NAMESPACE="$SAVED_NAMESPACE"
  fi

  if [ "$LOCAL_MODE" -eq 1 ]; then
    return 0
  fi

  reused_url=0
  reused_token=0

  if [ -z "$URL" ] && [ -n "$SAVED_URL" ]; then
    URL="$SAVED_URL"
    reused_url=1
  fi

  url_norm="$(strip_trailing_slashes "$URL")"
  saved_url_norm="$(strip_trailing_slashes "$SAVED_URL")"

  if [ -z "$TOKEN" ] && [ -n "$SAVED_TOKEN" ] && [ -n "$url_norm" ]; then
    if [ "$url_norm" = "$saved_url_norm" ]; then
      TOKEN="$SAVED_TOKEN"
      reused_token=1
    elif [ -n "$saved_url_norm" ]; then
      printf 'Note: Saved token in %s belongs to %s; pass --token for %s if required.\n' \
        "$cfg_path" "$saved_url_norm" "$url_norm"
    fi
  fi

  if [ "$reused_token" -eq 1 ]; then
    printf 'Reusing saved token for %s from %s\n' "$url_norm" "$cfg_path"
  elif [ "$reused_url" -eq 1 ]; then
    printf 'Reusing saved server URL %s from %s\n' "$url_norm" "$cfg_path"
  fi
}

detect_linux_libc() {
  case "$LIBC" in
    gnu|musl)
      printf '%s' "$LIBC"
      return
      ;;
  esac

  if ! command -v ldd >/dev/null 2>&1; then
    printf 'musl'
    return
  fi

  ldd_out="$(ldd --version 2>&1 || true)"
  case "$ldd_out" in
    *musl*|*MUSL*)
      printf 'musl'
      return
      ;;
  esac

  # Release gnu binaries are built on Ubuntu 22.04 (glibc 2.35); prefer static musl on older glibc.
  glibc_ver="$(printf '%s\n' "$ldd_out" | awk 'NR==1 { sub(/[[:space:]]+$/, ""); if (match($0, /[0-9]+\.[0-9]+$/)) print substr($0, RSTART, RLENGTH) }')"
  if [ -n "$glibc_ver" ]; then
    major="${glibc_ver%%.*}"
    minor="${glibc_ver#*.}"
    if [ "$major" -gt 2 ] || { [ "$major" -eq 2 ] && [ "$minor" -ge 35 ]; }; then
      printf 'gnu'
      return
    fi
  fi

  printf 'musl'
}

detect_target() {
  os="$(uname -s)"
  arch="$(uname -m)"
  case "$os" in
    Darwin)
      case "$arch" in
        arm64|aarch64) printf 'aarch64-apple-darwin' ;;
        *)             die "Unsupported macOS architecture: $arch (only Apple Silicon aarch64 is supported)" ;;
      esac
      ;;
    Linux)
      libc="$(detect_linux_libc)"
      case "$arch" in
        arm64|aarch64) printf 'aarch64-unknown-linux-%s' "$libc" ;;
        x86_64|amd64)  printf 'x86_64-unknown-linux-%s' "$libc" ;;
        *)             die "Unsupported Linux architecture: $arch" ;;
      esac
      ;;
    *)
      die "Unsupported OS: $os (on Windows, use scripts/install.ps1)"
      ;;
  esac
}

resolve_version() {
  if [ -n "$VERSION" ]; then
    printf '%s' "$VERSION"
    return
  fi
  # Fetch the newest release (including pre-releases) via releases.atom to avoid API rate limits.
  tag="$(curl -fsSL "https://github.com/${REPO}/releases.atom" \
    | sed -n 's|.*/releases/tag/\([^"<?&]*\)".*|\1|p' \
    | head -n 1)"
  [ -n "$tag" ] || die "No GitHub Release found for ${REPO}. Pass --version <tag> or build from source."
  printf '%s' "$tag"
}

verify_checksum() {
  archive_name="$1"
  archive_path="$2"
  sums_path="$3"
  expected="$(awk -v name="$archive_name" '$2 == name || $2 == "*" name { print $1; exit }' "$sums_path")"
  [ -n "$expected" ] || die "Checksum entry for ${archive_name} missing in SHA256SUMS.txt"
  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "$archive_path" | awk '{ print $1 }')"
  elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 "$archive_path" | awk '{ print $1 }')"
  else
    die "Neither sha256sum nor shasum is available to verify checksum"
  fi
  [ "$actual" = "$expected" ] || die "Checksum mismatch for ${archive_name}: expected ${expected}, got ${actual}"
}

detect_server_target() {
  os="$(uname -s)"
  arch="$(uname -m)"
  if [ "$os" != "Linux" ]; then
    die "Prebuilt shiyid server binaries are only published for Linux (x86_64/aarch64). On ${os}, run Docker: ghcr.io/${REPO}"
  fi
  case "$arch" in
    arm64|aarch64) printf 'aarch64-unknown-linux-gnu' ;;
    x86_64|amd64)  printf 'x86_64-unknown-linux-gnu' ;;
    *)             die "Unsupported Linux server architecture: $arch" ;;
  esac
}

detect_saved_modes() {
  if [ "$INIT_SERVER" -eq 1 ] && [ "$DOCKER_MODE" -eq 0 ] && [ -f "${CONFIG_DIR}/compose.yaml" ]; then
    DOCKER_MODE=1
  elif [ "$INIT_SERVER" -eq 0 ] && [ "$LOCAL_MODE" -eq 0 ] && [ "$URL_SET" -eq 0 ] && [ -z "$URL" ] && [ -z "$CLIENT" ] && [ ! -x "${BIN_DIR}/shiyi" ] && [ -f "${CONFIG_DIR}/compose.yaml" ]; then
    INIT_SERVER=1
    DOCKER_MODE=1
  fi
  if [ "$LOCAL_MODE" -eq 1 ] || [ "$URL_SET" -eq 1 ] || [ -n "$URL" ] || [ "$INIT_SERVER" -eq 1 ]; then
    return 0
  fi
  cfg_path="${CONFIG_DIR}/client.json"
  if [ -f "$cfg_path" ]; then
    saved_u="$(read_json_string "$cfg_path" url)"
    saved_db="$(read_json_string "$cfg_path" db_path)"
    if [ -z "$saved_u" ] && [ -n "$saved_db" ]; then
      LOCAL_MODE=1
      return 0
    fi
  fi
  if [ -x "${BIN_DIR}/shiyi" ]; then
    if "${BIN_DIR}/shiyi" --version 2>/dev/null | grep -q '(local)'; then
      LOCAL_MODE=1
    fi
  fi
}

install_archive_binary() {
  tag="$1"
  archive_name="$2"
  bin_name="$3"
  base_url="https://github.com/${REPO}/releases/download/${tag}"
  sums_path="${TMP_DIR}/SHA256SUMS.txt"

  if [ ! -f "$sums_path" ]; then
    curl -fsSL "${base_url}/SHA256SUMS.txt" -o "$sums_path"
  fi

  printf 'Downloading %s (%s)...\n' "$archive_name" "$tag"
  curl -fsSL "${base_url}/${archive_name}" -o "${TMP_DIR}/${archive_name}"
  verify_checksum "$archive_name" "${TMP_DIR}/${archive_name}" "$sums_path"

  extract_dir="${TMP_DIR}/extract-${bin_name}"
  rm -rf "$extract_dir"
  mkdir -p "$extract_dir" "$BIN_DIR"
  tar -xzf "${TMP_DIR}/${archive_name}" -C "$extract_dir"
  [ -f "${extract_dir}/${bin_name}" ] || die "Expected binary '${bin_name}' missing from ${archive_name}"
  tmp_bin="${BIN_DIR}/.${bin_name}.tmp.$$"
  rm -f "$tmp_bin"
  cp "${extract_dir}/${bin_name}" "$tmp_bin"
  chmod 0755 "$tmp_bin"
  mv -f "$tmp_bin" "${BIN_DIR}/${bin_name}"
}

install_binaries() {
  tag="$1"
  target="$2"
  tag_ver="${tag#v}"

  if need_client_binary; then
    want_mode="remote"
    if [ "$LOCAL_MODE" -eq 1 ]; then
      want_mode="local"
    fi
    cur_ver="$(detect_binary_version "${BIN_DIR}/shiyi")"
    cur_mode="$(detect_binary_mode "${BIN_DIR}/shiyi")"
    if [ "$FORCE" -ne 1 ] && [ "$cur_mode" = "$want_mode" ] && is_version_up_to_date "$cur_ver" "$tag_ver"; then
      printf 'shiyi is already up to date (%s, %s); skipping download.\n' "$cur_ver" "$cur_mode"
    else
      if [ "$LOCAL_MODE" -eq 1 ]; then
        install_archive_binary "$tag" "shiyi-local-${target}.tar.gz" "shiyi"
        printf 'Installed standalone local shiyi to %s/shiyi\n' "$BIN_DIR"
      else
        install_archive_binary "$tag" "shiyi-${target}.tar.gz" "shiyi"
        printf 'Installed remote client shiyi to %s/shiyi\n' "$BIN_DIR"
      fi
      INSTALLED_BIN=1
      CLIENT_BIN_UPDATED=1
    fi
  fi

  if [ "$INIT_SERVER" -eq 1 ] && [ "$DOCKER_MODE" -eq 0 ]; then
    cur_srv_ver="$(detect_binary_version "${BIN_DIR}/shiyid")"
    if [ "$FORCE" -ne 1 ] && is_version_up_to_date "$cur_srv_ver" "$tag_ver"; then
      printf 'shiyid is already up to date (%s); skipping download.\n' "$cur_srv_ver"
    else
      srv_target="$(detect_server_target)"
      install_archive_binary "$tag" "shiyid-${srv_target}.tar.gz" "shiyid"
      printf 'Installed shiyid server to %s/shiyid\n' "$BIN_DIR"
      INSTALLED_BIN=1
      SERVER_BIN_UPDATED=1
    fi
  fi
}

write_client_config() {
  mkdir -p "$CONFIG_DIR"
  cfg_path="${CONFIG_DIR}/client.json"
  ns_esc="$(json_escape "$NAMESPACE")"

  if [ -n "$URL" ]; then
    url_clean="$(strip_trailing_slashes "$URL")"
    saved_url_clean="$(strip_trailing_slashes "$SAVED_URL")"
    if [ -f "$cfg_path" ] && [ "$url_clean" = "$saved_url_clean" ] && [ "$TOKEN" = "$SAVED_TOKEN" ] && [ "$NAMESPACE" = "${SAVED_NAMESPACE:-default}" ]; then
      return 0
    fi
    url_esc="$(json_escape "$url_clean")"
    (
      umask 077
      {
        printf '{\n'
        printf '  "url": "%s",\n' "$url_esc"
        if [ -n "$TOKEN" ]; then
          tok_esc="$(json_escape "$TOKEN")"
          printf '  "token": "%s",\n' "$tok_esc"
        fi
        if [ -n "$SAVED_TIMEOUT_MS" ]; then
          printf '  "namespace": "%s",\n' "$ns_esc"
          printf '  "resolve_timeout_ms": %s\n' "$SAVED_TIMEOUT_MS"
        else
          printf '  "namespace": "%s"\n' "$ns_esc"
        fi
        printf '}\n'
      } > "$cfg_path"
      chmod 600 "$cfg_path"
    )
    printf 'Wrote remote client config to %s\n' "$cfg_path"
  elif [ "$LOCAL_MODE" -eq 1 ]; then
    if [ -f "$cfg_path" ] && [ -z "$SAVED_URL" ] && [ -n "$SAVED_DB" ] && [ "$NAMESPACE" = "${SAVED_NAMESPACE:-default}" ]; then
      return 0
    fi
    db_path_val="${SAVED_DB:-${CONFIG_DIR}/shiyi.db}"
    db_esc="$(json_escape "$db_path_val")"
    (
      umask 077
      cat > "$cfg_path" <<EOF
{
  "db_path": "${db_esc}",
  "namespace": "${ns_esc}"
}
EOF
      chmod 600 "$cfg_path"
    )
    printf 'Wrote local SQLite client config to %s\n' "$cfg_path"
  elif [ -n "$TOKEN" ]; then
    printf 'Warning: --token was provided without --url and no saved URL exists in %s; token was not written.\n' "$cfg_path" >&2
  fi
}

is_antigravity_installed() {
  plugin_dir="${HOME}/.gemini/config/plugins/shiyi"
  [ -f "${plugin_dir}/plugin.json" ] \
    || [ -f "${plugin_dir}/hooks.json" ] \
    || [ -f "${plugin_dir}/mcp_config.json" ] \
    || [ -f "${plugin_dir}/skills/shiyi-memory-organize/SKILL.md" ]
}

is_codex_installed() {
  codex_dir="${HOME}/.codex"
  if [ -f "${codex_dir}/hooks.json" ] && grep -q 'shiyi hook' "${codex_dir}/hooks.json"; then
    return 0
  fi
  if [ -f "${codex_dir}/skills/shiyi-memory-organize/SKILL.md" ]; then
    return 0
  fi
  if [ -f "${codex_dir}/config.toml" ] && grep -q '^\[mcp_servers\.shiyi\]' "${codex_dir}/config.toml"; then
    return 0
  fi
  return 1
}

configure_antigravity() {
  is_auto="${1:-0}"
  plugin_dir="${HOME}/.gemini/config/plugins/shiyi"
  stage="${TMP_DIR}/antigravity"
  rm -rf "$stage"
  mkdir -p "$stage"
  shiyi_bin="$(json_escape "${BIN_DIR}/shiyi")"
  changed=0

  cat > "${stage}/plugin.json" <<'EOF'
{
  "name": "shiyi",
  "author": {
    "name": "Hanxun Wu"
  }
}
EOF

  cat > "${stage}/hooks.json" <<EOF
{
  "shiyi-memory": {
    "SessionStart": [
      {
        "type": "command",
        "command": "${shiyi_bin} hook SessionStart",
        "timeout": 5
      }
    ],
    "PreInvocation": [
      {
        "type": "command",
        "command": "${shiyi_bin} hook PreInvocation",
        "timeout": 5
      }
    ],
    "PreToolUse": [
      {
        "matcher": "*",
        "hooks": [
          {
            "type": "command",
            "command": "${shiyi_bin} hook PreToolUse",
            "timeout": 5
          }
        ]
      }
    ],
    "PostToolUse": [
      {
        "matcher": "*",
        "hooks": [
          {
            "type": "command",
            "command": "${shiyi_bin} hook PostToolUse",
            "timeout": 5
          }
        ]
      }
    ]
  }
}
EOF

  "${BIN_DIR}/shiyi" skill > "${stage}/SKILL.md"

  cat > "${stage}/mcp_config.json" <<EOF
{
  "mcpServers": {
    "shiyi": {
      "command": "${shiyi_bin}",
      "args": [
        "mcp"
      ]
    }
  }
}
EOF

  if write_if_changed "${plugin_dir}/plugin.json" "${stage}/plugin.json"; then changed=1; fi
  if write_if_changed "${plugin_dir}/hooks.json" "${stage}/hooks.json"; then changed=1; fi
  if write_if_changed "${plugin_dir}/skills/shiyi-memory-organize/SKILL.md" "${stage}/SKILL.md"; then changed=1; fi
  if write_if_changed "${plugin_dir}/mcp_config.json" "${stage}/mcp_config.json"; then changed=1; fi

  if [ "$changed" -eq 1 ]; then
    if [ "$is_auto" -eq 1 ]; then
      printf 'Updated Antigravity plugin in %s\n' "$plugin_dir"
    else
      printf 'Configured Antigravity plugin in %s\n' "$plugin_dir"
    fi
  else
    printf 'Antigravity plugin in %s is already up to date.\n' "$plugin_dir"
  fi
}

configure_codex() {
  is_auto="${1:-0}"
  codex_dir="${HOME}/.codex"
  stage="${TMP_DIR}/codex"
  rm -rf "$stage"
  mkdir -p "$stage" "$codex_dir"
  hooks_path="${codex_dir}/hooks.json"
  shiyi_bin="$(json_escape "${BIN_DIR}/shiyi")"
  changed=0

  if [ -f "$hooks_path" ] && [ "$FORCE" -ne 1 ] && ! grep -q 'shiyi hook' "$hooks_path"; then
    if [ "$is_auto" -eq 0 ]; then
      printf 'Skipped %s because it already exists without Shiyi hooks (pass --force to overwrite).\n' "$hooks_path" >&2
    fi
  else
    cat > "${stage}/hooks.json" <<EOF
{
  "description": "Shiyi proactive memory hooks for OpenAI Codex",
  "hooks": {
    "SessionStart": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "${shiyi_bin} hook --host codex SessionStart",
            "timeout": 5
          }
        ]
      }
    ],
    "UserPromptSubmit": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "${shiyi_bin} hook --host codex UserPromptSubmit",
            "timeout": 5
          }
        ]
      }
    ],
    "PreToolUse": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "${shiyi_bin} hook --host codex PreToolUse",
            "timeout": 5,
            "includeWorkspaceRoots": true
          }
        ]
      }
    ],
    "PostToolUse": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "${shiyi_bin} hook --host codex PostToolUse",
            "timeout": 5,
            "includeWorkspaceRoots": true
          }
        ]
      }
    ]
  }
}
EOF
    if write_if_changed "$hooks_path" "${stage}/hooks.json"; then
      changed=1
      if [ "$is_auto" -eq 0 ]; then
        printf 'Configured Codex hooks in %s\n' "$hooks_path"
      fi
    fi
  fi

  skill_dir="${codex_dir}/skills/shiyi-memory-organize"
  "${BIN_DIR}/shiyi" skill > "${stage}/SKILL.md"
  if write_if_changed "${skill_dir}/SKILL.md" "${stage}/SKILL.md"; then
    changed=1
    if [ "$is_auto" -eq 0 ]; then
      printf 'Installed Codex memory-organize skill in %s\n' "$skill_dir"
    fi
  fi

  cfg_toml="${codex_dir}/config.toml"
  if [ -f "$cfg_toml" ] && grep -q '^\[mcp_servers\.shiyi\]' "$cfg_toml"; then
    if [ "$is_auto" -eq 0 ]; then
      printf 'Codex MCP entry [mcp_servers.shiyi] already exists in %s; left unchanged.\n' "$cfg_toml"
    fi
  else
    {
      printf '\n[mcp_servers.shiyi]\n'
      printf 'command = "%s"\n' "$shiyi_bin"
      printf 'args = ["mcp"]\n'
    } >> "$cfg_toml"
    changed=1
    if [ "$is_auto" -eq 0 ]; then
      printf 'Added [mcp_servers.shiyi] (stdio bridge via shiyi mcp) to %s\n' "$cfg_toml"
    fi
  fi

  if [ "$is_auto" -eq 1 ]; then
    if [ "$changed" -eq 1 ]; then
      printf 'Updated Codex integration in %s\n' "$codex_dir"
    else
      printf 'Codex integration in %s is already up to date.\n' "$codex_dir"
    fi
  elif [ "$changed" -eq 0 ]; then
    printf 'Codex integration in %s is already up to date.\n' "$codex_dir"
  fi
}

codex_hooks_ready() {
  command -v python3 >/dev/null 2>&1 || return 2
  python3 - "$BIN_DIR/shiyi" <<'PY'
import json, signal, subprocess, sys

events = ("SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse")
pending = {event.lower(): f"{sys.argv[1]} hook --host codex {event}" for event in events}
server = subprocess.Popen(["codex", "app-server"], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, universal_newlines=True)
try:
    signal.signal(signal.SIGALRM, lambda *_: sys.exit(2))
    signal.alarm(10)
    server.stdin.write("""{"id":1,"method":"initialize","params":{"clientInfo":{"name":"shiyi","version":"1"},"capabilities":{"experimentalApi":true}}}
{"method":"initialized","params":{}}
{"id":2,"method":"hooks/list","params":{"cwds":[]}}
""")
    server.stdin.flush()
    for line in server.stdout:
        reply = json.loads(line)
        if reply.get("id") != 2:
            continue
        for hook in reply["result"]["data"][0]["hooks"]:
            event = hook["eventName"].lower()
            if (event in pending and hook.get("command") == pending[event]
                    and hook["enabled"] and hook["trustStatus"] in ("managed", "trusted")):
                del pending[event]
        sys.exit(3 if pending else 0)
    sys.exit(2)
except (OSError, ValueError, KeyError, IndexError, TypeError):
    sys.exit(2)
finally:
    server.stdin.close()
    try:
        server.wait(timeout=1)
    except subprocess.TimeoutExpired:
        server.kill()
        server.wait()
PY
}

check_codex_hooks() {
  if ! command -v codex >/dev/null 2>&1; then
    printf 'Codex CLI not found. Review Shiyi hooks in Settings > Hooks.\n' >&2
    return
  fi
  if codex_hooks_ready; then
    printf 'All four Shiyi hooks are enabled and trusted in Codex.\n'
    return
  elif [ "$?" -eq 3 ]; then
    printf 'Some Shiyi hooks are missing, disabled or untrusted.\n' >&2
  else
    printf 'Could not verify Shiyi hooks with Codex.\n' >&2
  fi
  # With curl | sh, stdin is the script. Codex on macOS needs the actual terminal device.
  if [ -n "${CI:-}" ] || [ ! -t 1 ] || { [ ! -t 0 ] && [ ! -p /dev/stdin ]; } || ! terminal=$(tty <&2); then
    printf 'Review Shiyi hooks with /hooks in Codex or Settings > Hooks.\n' >&2
    return
  fi
  printf 'Open the Codex hook review menu now? [Y/n] ' >&2
  IFS= read -r answer <"$terminal" || return 0
  case "$answer" in
    ''|[Yy]|[Yy][Ee][Ss])
      printf 'If the review menu does not appear at startup, type /hooks.\n'
      codex <"$terminal" || printf 'Could not open Codex. Run /hooks in Codex to review.\n' >&2
      ;;
  esac
}

auto_update_installed_clients() {
  [ -x "${BIN_DIR}/shiyi" ] || return 0
  if [ "$CLIENT" != "antigravity" ] && is_antigravity_installed; then
    configure_antigravity 1
  fi
  if [ "$CLIENT" != "codex" ] && is_codex_installed; then
    configure_codex 1
  fi
}

deploy_docker_server() {
  tag="$1"
  tag_ver="${tag#v}"
  need_cmd docker
  repo_lower="$(printf '%s' "$REPO" | tr '[:upper:]' '[:lower:]')"
  if [ -n "$VERSION" ]; then
    image_ref="ghcr.io/${repo_lower}:${tag#v}"
  else
    image_ref="ghcr.io/${repo_lower}:latest"
  fi

  mkdir -p "$CONFIG_DIR"
  env_path="${CONFIG_DIR}/server.env"
  compose_path="${CONFIG_DIR}/compose.yaml"

  if [ "$FORCE" -ne 1 ] && [ -f "$env_path" ] && [ -f "$compose_path" ]; then
    current_image="$(awk '/^[[:space:]]*image:[[:space:]]*/ { sub(/^[[:space:]]*image:[[:space:]]*/, ""); sub(/[[:space:]]*$/, ""); print; exit }' "$compose_path")"
    running_ver="$(detect_docker_version)"
    if [ "$current_image" = "$image_ref" ] && is_version_up_to_date "$running_ver" "$tag_ver"; then
      printf 'shiyid Docker container is already up to date (%s); skipping.\n' "$running_ver"
      return 0
    fi
  fi

  if [ -f "$env_path" ]; then
    printf 'Server env already exists at %s; left unchanged.\n' "$env_path"
  else
    (
      umask 077
      docker pull "$image_ref"
      docker run --rm --entrypoint /usr/local/bin/shiyid "$image_ref" init > "$env_path"
      cat >> "$env_path" <<'EOF'
# SHIYI_PUBLIC_BASE_URL=https://shiyi.example.com
# SHIYI_TRUST_PROXY=true
# SHIYI_EMBEDDING_URL=https://generativelanguage.googleapis.com/v1beta/openai/embeddings
# SHIYI_EMBEDDING_API_KEY=
# SHIYI_EMBEDDING_MODEL=gemini-embedding-2
EOF
      chmod 600 "$env_path"
    )
    printf 'Generated server credentials in %s\n' "$env_path"
  fi

  if [ -f "$compose_path" ]; then
    tmp_compose="${TMP_DIR}/compose.yaml"
    (
      umask 077
      sed "s|^[[:space:]]*image:[[:space:]]*ghcr\.io/.*|    image: ${image_ref}|" "$compose_path" > "$tmp_compose"
      mv "$tmp_compose" "$compose_path"
      chmod 600 "$compose_path"
    )
  else
    (
      umask 077
      cat > "$compose_path" <<EOF
name: shiyi
services:
  shiyid:
    image: ${image_ref}
    container_name: shiyid
    restart: unless-stopped
    env_file: server.env
    ports:
      - "127.0.0.1:7420:7420"
    volumes:
      - shiyi_data:/var/lib/shiyi
volumes:
  shiyi_data:
EOF
      chmod 600 "$compose_path"
    )
    printf 'Wrote Docker Compose config to %s\n' "$compose_path"
  fi

  (cd "$CONFIG_DIR" && docker compose pull && docker compose up -d)
  DOCKER_UPDATED=1
  printf 'Deployed shiyid Docker container (%s) from %s\n' "$image_ref" "$compose_path"
}

init_server_env() {
  mkdir -p "$CONFIG_DIR"
  env_path="${CONFIG_DIR}/server.env"
  if [ -f "$env_path" ]; then
    printf 'Server env already exists at %s; left unchanged.\n' "$env_path"
  else
    (
      umask 077
      "${BIN_DIR}/shiyid" init > "$env_path"
      cat >> "$env_path" <<'EOF'
# SHIYI_PUBLIC_BASE_URL=https://shiyi.example.com
# SHIYI_TRUST_PROXY=true
# SHIYI_EMBEDDING_URL=https://generativelanguage.googleapis.com/v1beta/openai/embeddings
# SHIYI_EMBEDDING_API_KEY=
# SHIYI_EMBEDDING_MODEL=gemini-embedding-2
EOF
    )
    printf 'Generated server credentials in %s\n' "$env_path"
  fi
  printf 'Start locally: set -a && . %s && set +a && %s/shiyid serve --listen 127.0.0.1:7420 --data-dir %s/data\n' \
    "$env_path" "$BIN_DIR" "$CONFIG_DIR"
  printf 'Or run Docker: docker run -d --name shiyid --env-file %s -p 7420:7420 -v shiyi-data:/var/lib/shiyi ghcr.io/%s\n' \
    "$env_path" "$REPO"
}

detect_shell_rc() {
  shell_name="$(basename "${SHELL:-}")"
  case "$shell_name" in
    zsh)
      if [ -n "${ZDOTDIR:-}" ] && [ "$ZDOTDIR" != "$HOME" ]; then
        printf '%s/.zshrc' "$ZDOTDIR"
      else
        printf '%s/.zshrc' '~'
      fi
      ;;
    bash)
      if [ "$(uname -s)" = "Darwin" ] && [ -f "$HOME/.bash_profile" ] && [ ! -f "$HOME/.bashrc" ]; then
        printf '%s/.bash_profile' '~'
      else
        printf '%s/.bashrc' '~'
      fi
      ;;
    fish)
      if [ -n "${XDG_CONFIG_HOME:-}" ] && [ "$XDG_CONFIG_HOME" != "$HOME/.config" ]; then
        printf '%s/fish/config.fish' "$XDG_CONFIG_HOME"
      else
        printf '%s/.config/fish/config.fish' '~'
      fi
      ;;
    ksh)
      printf '%s/.kshrc' '~'
      ;;
    *)
      printf '%s/.profile' '~'
      ;;
  esac
}

check_path() {
  case ":${PATH}:" in
    *":${BIN_DIR}:"*) ;;
    *)
      rc_file="$(detect_shell_rc)"
      bin_dir_sq="$(sh_single_quote_escape "$BIN_DIR")"
      if [ "$(basename "${SHELL:-}")" = "fish" ]; then
        printf 'Note: %s is not in your PATH. Add it with:\n  set -gx PATH "%s" $%s\n' "$BIN_DIR" "$BIN_DIR" "PATH"
        printf "Or persist it in %s:\n  echo 'set -gx PATH \"%s\" \$PATH' >> %s\n" "$rc_file" "$bin_dir_sq" "$rc_file"
      else
        printf 'Note: %s is not in your PATH. Add it with:\n  export PATH="%s:$%s"\n' "$BIN_DIR" "$BIN_DIR" "PATH"
        printf "Or persist it in %s:\n  echo 'export PATH=\"%s:\$PATH\"' >> %s\n" "$rc_file" "$bin_dir_sq" "$rc_file"
      fi
      ;;
  esac
}

main() {
  parse_args "$@"
  need_cmd curl
  need_cmd tar

  TMP_DIR="$(mktemp -d)"
  trap 'rm -rf "$TMP_DIR"' EXIT INT TERM

  target="$(detect_target)"
  tag="$(resolve_version)"
  tag_ver="${tag#v}"
  target_ver="$(normalize_ver "$tag")"
  detect_saved_modes
  installed_ver="$(detect_installed_version)"

  manifest_path=""
  if [ -n "$installed_ver" ] && ver_lt "$installed_ver" "$target_ver"; then
    if fetch_migration_file "$tag" "manifest.txt" "${TMP_DIR}/manifest.txt"; then
      manifest_path="${TMP_DIR}/manifest.txt"
      run_upgrade_stops "$manifest_path" "$installed_ver" "$target_ver"
      installed_ver="$(detect_installed_version)"
    fi
  fi

  install_binaries "$tag" "$target"

  if [ -n "$manifest_path" ] && [ -n "$installed_ver" ] && ver_lt "$installed_ver" "$target_ver"; then
    run_migrations "$manifest_path" "$tag" "$installed_ver" "$target_ver"
  fi

  if [ "$CLIENT_BIN_UPDATED" -eq 1 ] || [ -n "$CLIENT" ] || [ "$URL_SET" -eq 1 ] || [ "$TOKEN_SET" -eq 1 ] || [ "$NAMESPACE_SET" -eq 1 ] || [ "$LOCAL_MODE_SET" -eq 1 ] || [ -n "$URL" ] || [ -n "$TOKEN" ]; then
    load_saved_client_config
    write_client_config
  fi

  case "$CLIENT" in
    antigravity) configure_antigravity 0 ;;
    codex)       configure_codex 0 ;;
  esac

  if [ "$CLIENT_BIN_UPDATED" -eq 1 ] && [ "${SHIYI_HOP_DEPTH:-0}" -eq 0 ]; then
    auto_update_installed_clients
  fi

  if [ "$INIT_SERVER" -eq 1 ]; then
    if [ "$DOCKER_MODE" -eq 1 ]; then
      deploy_docker_server "$tag"
    elif [ "$SERVER_BIN_UPDATED" -eq 1 ] || [ ! -f "${CONFIG_DIR}/server.env" ]; then
      init_server_env
    fi
  fi

  if [ "$INSTALLED_BIN" -eq 1 ] || [ "$DOCKER_UPDATED" -eq 1 ]; then
    record_installed_version "$tag_ver"
  fi

  if [ "$INSTALLED_BIN" -eq 1 ] && [ "${SHIYI_SKIP_PATH_NOTE:-0}" != "1" ]; then
    check_path
  fi

  if [ "${SHIYI_HOP_DEPTH:-0}" -eq 0 ] && need_client_binary &&
    { [ "$CLIENT" != antigravity ] || [ "$CLIENT_BIN_UPDATED" -eq 1 ]; } && is_codex_installed; then
    check_codex_hooks
  fi
}

main "$@"
