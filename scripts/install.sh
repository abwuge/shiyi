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
LOCAL_MODE=0
INIT_SERVER=0
FORCE=0

usage() {
  cat <<'EOF'
Install Shiyi (拾遗) binaries and optionally configure a client or server.

Usage:
  install.sh [options]

Options:
  --version <tag>           Release tag to install (default: latest release, including pre-releases)
  --bin-dir <dir>           Destination directory for binaries (default: ~/.local/bin)
  --libc <auto|gnu|musl>    Linux C library variant (default: auto; prefers musl on musl or glibc < 2.35)
  --client <name>           Configure hook client: antigravity | codex
  --url <url>               Remote shiyid server URL (e.g. https://shiyi.example.com)
  --token <token>           Bearer API token for remote shiyid server
  --namespace <ns>          Memory namespace (default: default)
  --local                   Configure local embedded SQLite mode (~/.config/shiyi/shiyi.db)
  --server                  Generate ~/.config/shiyi/server.env via shiyid init
  --force                   Overwrite existing Codex hooks.json if present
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
        shift 2
        ;;
      --token)
        [ $# -ge 2 ] || die "--token requires a value"
        TOKEN="$2"
        shift 2
        ;;
      --namespace)
        [ $# -ge 2 ] || die "--namespace requires a value"
        NAMESPACE="$2"
        shift 2
        ;;
      --local)
        LOCAL_MODE=1
        shift
        ;;
      --server)
        INIT_SERVER=1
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
  if [ "$LOCAL_MODE" -eq 1 ] && [ -n "$URL" ]; then
    die "Use either --local or --url, not both"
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

install_binaries() {
  tag="$1"
  target="$2"
  archive_name="shiyi-${target}.tar.gz"
  base_url="https://github.com/${REPO}/releases/download/${tag}"

  printf 'Downloading Shiyi %s (%s)...\n' "$tag" "$target"
  curl -fsSL "${base_url}/${archive_name}" -o "${TMP_DIR}/${archive_name}"
  curl -fsSL "${base_url}/SHA256SUMS.txt" -o "${TMP_DIR}/SHA256SUMS.txt"
  verify_checksum "$archive_name" "${TMP_DIR}/${archive_name}" "${TMP_DIR}/SHA256SUMS.txt"

  tar -xzf "${TMP_DIR}/${archive_name}" -C "${TMP_DIR}"
  mkdir -p "$BIN_DIR"
  for bin in shiyi shiyi-hook shiyid; do
    [ -f "${TMP_DIR}/${bin}" ] || die "Expected binary '${bin}' missing from archive"
    cp "${TMP_DIR}/${bin}" "${BIN_DIR}/${bin}"
    chmod 0755 "${BIN_DIR}/${bin}"
  done
  printf 'Installed shiyi, shiyi-hook, and shiyid to %s\n' "$BIN_DIR"
}

write_client_config() {
  mkdir -p "$CONFIG_DIR"
  cfg_path="${CONFIG_DIR}/client.json"
  ns_esc="$(json_escape "$NAMESPACE")"

  if [ -n "$URL" ]; then
    url_clean="${URL%/}"
    url_esc="$(json_escape "$url_clean")"
    (
      umask 077
      if [ -n "$TOKEN" ]; then
        tok_esc="$(json_escape "$TOKEN")"
        cat > "$cfg_path" <<EOF
{
  "url": "${url_esc}",
  "token": "${tok_esc}",
  "namespace": "${ns_esc}"
}
EOF
      else
        cat > "$cfg_path" <<EOF
{
  "url": "${url_esc}",
  "namespace": "${ns_esc}"
}
EOF
      fi
    )
    printf 'Wrote remote client config to %s\n' "$cfg_path"
  elif [ "$LOCAL_MODE" -eq 1 ]; then
    db_esc="$(json_escape "${CONFIG_DIR}/shiyi.db")"
    (
      umask 077
      cat > "$cfg_path" <<EOF
{
  "db_path": "${db_esc}",
  "namespace": "${ns_esc}"
}
EOF
    )
    printf 'Wrote local SQLite client config to %s\n' "$cfg_path"
  fi
}

configure_antigravity() {
  plugin_dir="${HOME}/.gemini/config/plugins/shiyi"
  mkdir -p "${plugin_dir}"
  hook_bin="$(json_escape "${BIN_DIR}/shiyi-hook")"

  cat > "${plugin_dir}/plugin.json" <<'EOF'
{
  "name": "shiyi",
  "author": {
    "name": "Hanxun Wu"
  }
}
EOF

  cat > "${plugin_dir}/hooks.json" <<EOF
{
  "shiyi-memory": {
    "SessionStart": [
      {
        "type": "command",
        "command": "${hook_bin} SessionStart",
        "timeout": 5
      }
    ],
    "PreInvocation": [
      {
        "type": "command",
        "command": "${hook_bin} PreInvocation",
        "timeout": 5
      }
    ],
    "PreToolUse": [
      {
        "matcher": "*",
        "hooks": [
          {
            "type": "command",
            "command": "${hook_bin} PreToolUse",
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
            "command": "${hook_bin} PostToolUse",
            "timeout": 5
          }
        ]
      }
    ],
    "Stop": [
      {
        "type": "command",
        "command": "${hook_bin} Stop",
        "timeout": 5
      }
    ]
  }
}
EOF

  skill_dir="${plugin_dir}/skills/shiyi-memory-organize"
  mkdir -p "${skill_dir}"
  "${BIN_DIR}/shiyi" skill > "${skill_dir}/SKILL.md"

  if [ -n "$URL" ]; then
    mcp_url="$(json_escape "${URL%/}/mcp")"
    (
      umask 077
      if [ -n "$TOKEN" ]; then
        tok_esc="$(json_escape "$TOKEN")"
        cat > "${plugin_dir}/mcp_config.json" <<EOF
{
  "mcpServers": {
    "shiyi": {
      "url": "${mcp_url}",
      "headers": {
        "Authorization": "Bearer ${tok_esc}"
      }
    }
  }
}
EOF
      else
        cat > "${plugin_dir}/mcp_config.json" <<EOF
{
  "mcpServers": {
    "shiyi": {
      "url": "${mcp_url}"
    }
  }
}
EOF
      fi
    )
  fi

  printf 'Configured Antigravity plugin in %s\n' "$plugin_dir"
}

configure_codex() {
  codex_dir="${HOME}/.codex"
  mkdir -p "$codex_dir"
  hooks_path="${codex_dir}/hooks.json"
  hook_bin="$(json_escape "${BIN_DIR}/shiyi-hook")"

  if [ -f "$hooks_path" ] && [ "$FORCE" -ne 1 ] && ! grep -q 'shiyi-hook' "$hooks_path"; then
    printf 'Skipped %s because it already exists without Shiyi hooks (pass --force to overwrite).\n' "$hooks_path" >&2
  else
    cat > "$hooks_path" <<EOF
{
  "description": "Shiyi (拾遗) proactive memory hooks for OpenAI Codex",
  "hooks": {
    "SessionStart": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "${hook_bin} --host codex SessionStart",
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
            "command": "${hook_bin} --host codex UserPromptSubmit",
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
            "command": "${hook_bin} --host codex PreToolUse",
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
            "command": "${hook_bin} --host codex PostToolUse",
            "timeout": 5,
            "includeWorkspaceRoots": true
          }
        ]
      }
    ],
    "Stop": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "${hook_bin} --host codex Stop",
            "timeout": 5
          }
        ]
      }
    ]
  }
}
EOF
    printf 'Configured Codex hooks in %s\n' "$hooks_path"
  fi

  skill_dir="${codex_dir}/skills/shiyi-memory-organize"
  mkdir -p "${skill_dir}"
  "${BIN_DIR}/shiyi" skill > "${skill_dir}/SKILL.md"
  printf 'Installed Codex memory-organize skill in %s\n' "$skill_dir"

  if [ -n "$URL" ]; then
    cfg_toml="${codex_dir}/config.toml"
    if [ -f "$cfg_toml" ] && grep -q '^\[mcp_servers\.shiyi\]' "$cfg_toml"; then
      printf 'Codex MCP entry [mcp_servers.shiyi] already exists in %s; left unchanged.\n' "$cfg_toml"
    else
      mcp_url="$(json_escape "${URL%/}/mcp")"
      (
        umask 077
        {
          printf '\n[mcp_servers.shiyi]\n'
          printf 'url = "%s"\n' "$mcp_url"
          if [ -n "$TOKEN" ]; then
            tok_esc="$(json_escape "$TOKEN")"
            printf '\n[mcp_servers.shiyi.http_headers]\n'
            printf 'Authorization = "Bearer %s"\n' "$tok_esc"
          fi
        } >> "$cfg_toml"
      )
      printf 'Added [mcp_servers.shiyi] to %s\n' "$cfg_toml"
    fi
  fi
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

check_path() {
  case ":${PATH}:" in
    *":${BIN_DIR}:"*) ;;
    *)
      printf 'Note: %s is not in your PATH. Add it with:\n  export PATH="%s:$%s"\n' "$BIN_DIR" "$BIN_DIR" "PATH"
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
  install_binaries "$tag" "$target"
  write_client_config

  case "$CLIENT" in
    antigravity) configure_antigravity ;;
    codex)       configure_codex ;;
  esac

  if [ "$INIT_SERVER" -eq 1 ]; then
    init_server_env
  fi

  check_path
}

main "$@"
