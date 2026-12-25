#!/usr/bin/env bash
set -euo pipefail

# Checks every Markdown file for lines longer than 200 characters.
check_line_lengths() {
  local file="$1"
  local line_no=0
  local line
  local failed=0
  while IFS= read -r line || [[ -n "$line" ]]; do
    line_no=$((line_no + 1))
    if (( ${#line} > 200 )); then
      printf '%s:%d: line exceeds 200 characters (%d)\n' "$file" "$line_no" "${#line}" >&2
      failed=1
    fi
  done < "$file"
  return "$failed"
}

# Checks every relative Markdown link `[text](target)` in a file.
check_relative_links() {
  local file="$1"
  local dir
  dir=$(dirname -- "$file")
  local line_no=0
  local line
  local failed=0
  local rest
  local target
  local clean_target
  local link_re='\[[^]]*\]\(([^)[:space:]]+)\)'
  while IFS= read -r line || [[ -n "$line" ]]; do
    line_no=$((line_no + 1))
    rest="$line"
    while [[ "$rest" =~ $link_re ]]; do
      target="${BASH_REMATCH[1]}"
      rest="${rest#*"${BASH_REMATCH[0]}"}"
      case "$target" in
        http://*|https://*|mailto:*|\#*)
          continue
          ;;
      esac
      clean_target="${target%%\#*}"
      clean_target="${clean_target%%\?*}"
      if [[ -z "$clean_target" ]]; then
        continue
      fi
      if [[ ! -e "$dir/$clean_target" ]]; then
        printf '%s:%d: broken relative link: %s\n' "$file" "$line_no" "$target" >&2
        failed=1
      fi
    done
  done < "$file"
  return "$failed"
}

# Validates all Markdown files in the repository (excluding .git and .agent).
main() {
  local failed=0
  local file
  while IFS= read -r -d '' file; do
    if ! check_line_lengths "$file"; then
      failed=1
    fi
    if ! check_relative_links "$file"; then
      failed=1
    fi
  done < <(find . \( -path './.git' -o -path './.agent' \) -prune -o -type f -name '*.md' -print0)
  return "$failed"
}

main "$@"
