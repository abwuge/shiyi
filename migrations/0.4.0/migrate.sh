#!/usr/bin/env sh
# Migrate from Shiyi <= 0.3.x (shiyi-hook binary + HTTP MCP tokens in agent configs)
# to Shiyi >= 0.4.0 (unified `shiyi hook` + secret-free `shiyi mcp` stdio bridge).
set -eu

BIN_DIR="${SHIYI_BIN_DIR:-$HOME/.local/bin}"
CONFIG_DIR="${SHIYI_CONFIG_DIR:-$HOME/.config/shiyi}"
SHIYI_BIN="${BIN_DIR}/shiyi"

json_escape() {
  printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g'
}

sed_escape() {
  printf '%s' "$1" | sed 's/[&|\\]/\\&/g'
}

persist_client_json_if_missing() {
  url_val="$1"
  tok_val="$2"
  [ -n "$url_val" ] || return 0
  cfg_path="${CONFIG_DIR}/client.json"
  if [ -f "$cfg_path" ] && grep -q '"url"' "$cfg_path"; then
    return 0
  fi
  mkdir -p "$CONFIG_DIR"
  url_clean="$(printf '%s' "$url_val" | sed 's:/mcp/*$::; s:/*$::')"
  url_esc="$(json_escape "$url_clean")"
  (
    umask 077
    {
      printf '{\n'
      printf '  "url": "%s",\n' "$url_esc"
      if [ -n "$tok_val" ]; then
        tok_esc="$(json_escape "$tok_val")"
        printf '  "token": "%s",\n' "$tok_esc"
      fi
      printf '  "namespace": "default"\n'
      printf '}\n'
    } > "$cfg_path"
    chmod 600 "$cfg_path"
  )
  printf 'Migration 0.4.0: preserved remote credentials in %s\n' "$cfg_path"
}

migrate_legacy_binary() {
  old_hook="${BIN_DIR}/shiyi-hook"
  if [ -f "$old_hook" ] || [ -L "$old_hook" ]; then
    rm -f "$old_hook"
    printf 'Migration 0.4.0: removed obsolete binary %s\n' "$old_hook"
  fi
}

migrate_antigravity() {
  plugin_dir="${HOME}/.gemini/config/plugins/shiyi"
  [ -d "$plugin_dir" ] || return 0

  shiyi_bin_esc="$(json_escape "$SHIYI_BIN")"
  shiyi_sed="$(sed_escape "$shiyi_bin_esc")"

  hooks_path="${plugin_dir}/hooks.json"
  if [ -f "$hooks_path" ] && grep -q 'shiyi-hook' "$hooks_path"; then
    tmp="${hooks_path}.migrate.tmp"
    sed "s|\"[^\"]*shiyi-hook|\"${shiyi_sed} hook|g" "$hooks_path" > "$tmp"
    mv "$tmp" "$hooks_path"
    printf 'Migration 0.4.0: updated %s to use shiyi hook\n' "$hooks_path"
  fi

  mcp_path="${plugin_dir}/mcp_config.json"
  if [ -f "$mcp_path" ] && grep -q '"url"' "$mcp_path" && ! grep -q '"command"' "$mcp_path"; then
    old_url="$(sed -n 's/.*"url"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$mcp_path" | head -n 1)"
    old_tok="$(sed -n 's/.*"Authorization"[[:space:]]*:[[:space:]]*"Bearer \([^"]*\)".*/\1/p' "$mcp_path" | head -n 1)"
    persist_client_json_if_missing "$old_url" "$old_tok"
    cat > "$mcp_path" <<EOF
{
  "mcpServers": {
    "shiyi": {
      "command": "${shiyi_bin_esc}",
      "args": [
        "mcp"
      ]
    }
  }
}
EOF
    printf 'Migration 0.4.0: switched %s from HTTP MCP to shiyi mcp stdio\n' "$mcp_path"
  fi
}

migrate_codex() {
  codex_dir="${HOME}/.codex"
  [ -d "$codex_dir" ] || return 0

  shiyi_bin_esc="$(json_escape "$SHIYI_BIN")"
  shiyi_sed="$(sed_escape "$shiyi_bin_esc")"

  hooks_path="${codex_dir}/hooks.json"
  if [ -f "$hooks_path" ] && grep -q 'shiyi-hook' "$hooks_path"; then
    tmp="${hooks_path}.migrate.tmp"
    sed "s|\"[^\"]*shiyi-hook|\"${shiyi_sed} hook|g" "$hooks_path" > "$tmp"
    mv "$tmp" "$hooks_path"
    printf 'Migration 0.4.0: updated %s to use shiyi hook\n' "$hooks_path"
  fi

  cfg_toml="${codex_dir}/config.toml"
  if [ -f "$cfg_toml" ] && grep -q '^\[mcp_servers\.shiyi\]' "$cfg_toml"; then
    has_legacy_url="$(awk '
      /^\[mcp_servers\.shiyi\]/ { in_s = 1; next }
      /^\[/ { in_s = 0 }
      in_s && /^[[:space:]]*url[[:space:]]*=/ { print "yes"; exit }
    ' "$cfg_toml")"
    if [ "$has_legacy_url" = "yes" ]; then
      old_url="$(awk '
        /^\[mcp_servers\.shiyi\]/ { in_s = 1; next }
        /^\[/ { in_s = 0 }
        in_s && /^[[:space:]]*url[[:space:]]*=/ {
          sub(/^[^"]*"/, ""); sub(/".*$/, ""); print; exit
        }
      ' "$cfg_toml")"
      old_tok="$(awk '
        /^\[mcp_servers\.shiyi\.http_headers\]/ { in_h = 1; next }
        /^\[/ { in_h = 0 }
        in_h && /^[[:space:]]*Authorization[[:space:]]*=/ {
          sub(/^[^"]*"Bearer /, ""); sub(/".*$/, ""); print; exit
        }
      ' "$cfg_toml")"
      persist_client_json_if_missing "$old_url" "$old_tok"

      tmp="${cfg_toml}.migrate.tmp"
      awk -v bin="$shiyi_bin_esc" '
        /^\[mcp_servers\.shiyi\]/ {
          print "[mcp_servers.shiyi]"
          print "command = \"" bin "\""
          print "args = [\"mcp\"]"
          skip = 1
          next
        }
        /^\[mcp_servers\.shiyi\.http_headers\]/ {
          skip = 1
          next
        }
        /^\[/ {
          skip = 0
        }
        !skip { print }
      ' "$cfg_toml" > "$tmp"
      mv "$tmp" "$cfg_toml"
      printf 'Migration 0.4.0: switched [mcp_servers.shiyi] in %s to shiyi mcp stdio\n' "$cfg_toml"
    fi
  fi
}

migrate_legacy_binary
migrate_antigravity
migrate_codex
