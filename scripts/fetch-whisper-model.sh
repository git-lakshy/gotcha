#!/usr/bin/env bash
# Downloads a ggml Whisper model from the official whisper.cpp repository on
# Hugging Face into models/, and checks it against the size and SHA-256 that
# Hugging Face publishes for the file. That catches a truncated or corrupted
# download; it does not protect against the repository itself being changed.
#
# Usage: scripts/fetch-whisper-model.sh [model]     (default: small)
set -euo pipefail

model="${1:-small}"
case "$model" in
  tiny | tiny.en | base | base.en | small | small.en | medium | medium.en | large-v3 | large-v3-turbo) ;;
  *)
    echo "unknown model: $model" >&2
    echo "choose: tiny[.en] base[.en] small[.en] medium[.en] large-v3 large-v3-turbo" >&2
    exit 2
    ;;
esac

root="$(cd "$(dirname "$0")/.." && pwd)"
dir="$root/models"
file="ggml-$model.bin"
url="https://huggingface.co/ggerganov/whisper.cpp/resolve/main/$file"
https_only=(--proto '=https' --proto-redir '=https' --tlsv1.2 --fail --silent --show-error)

# Read from the first response, without following the redirect to storage.
headers="$(curl "${https_only[@]}" --head "$url" | tr -d '\r')"
header() {
  awk -v name="$1:" 'tolower($1) == name { gsub(/"/, "", $2); print $2; exit }' <<<"$headers"
}
want_sha="$(header x-linked-etag)"
want_size="$(header x-linked-size)"
if [[ ! "$want_sha" =~ ^[0-9a-f]{64}$ || ! "$want_size" =~ ^[0-9]+$ ]]; then
  echo "Hugging Face sent no checksum for $file; not downloading it unverified" >&2
  exit 1
fi

check() {
  [[ "$(wc -c <"$1")" -eq "$want_size" ]] && echo "$want_sha  $1" | sha256sum --check --status
}

mkdir -p "$dir"
if [[ -f "$dir/$file" ]] && check "$dir/$file"; then
  echo "$dir/$file is already there and verified"
else
  part="$(mktemp "$dir/$file.XXXXXX")"
  trap 'rm -f "$part"' EXIT
  echo "downloading $file ($((want_size / 1024 / 1024)) MB)"
  curl "${https_only[@]}" --location --output "$part" "$url"
  if ! check "$part"; then
    echo "size or checksum mismatch; discarded" >&2
    exit 1
  fi
  mv "$part" "$dir/$file"
  echo "saved $dir/$file"
fi
echo "add to .env: WHISPER_MODEL=models/$file"
