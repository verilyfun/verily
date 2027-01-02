#!/usr/bin/env bash
set -euo pipefail

# Builds the linux/amd64 release server image, boots it against a throwaway
# PostGIS container under LeptosKit Cloud's container limits, and waits for
# /healthz and /readyz. `devenv shell test:server-image` and the
# `server-image` job in .github/workflows/ci.yml both run this.
#
# The server runs its migrations before it listens, so a healthy answer also
# proves that they apply to an empty database. The secrets below are random
# and die with the containers.

cd "$(dirname "${BASH_SOURCE[0]}")/.."

if ! docker info >/dev/null 2>&1; then
	echo "The server image check needs a running Docker or Podman machine." >&2
	exit 69
fi

# CI loads the same tag with Buildx before running the boot check.
if [[ ${1:-} != --no-build ]]; then
	export BUILDAH_FORMAT=docker
	docker build --platform linux/amd64 --file Dockerfile --tag verily-kit:local .
fi

# LeptosKit Cloud refuses to run as root, and can't tell that from a name.
image_user="$(docker image inspect --format '{{.Config.User}}' verily-kit:local)"
if [[ ! "$image_user" =~ ^[1-9][0-9]*(:[0-9]+)?$ ]]; then
	echo "The production image must name its user by number, not '$image_user'." >&2
	exit 1
fi
# Compose sets the storage mode too, which would hide that the image lost its
# own. The cloud sets none, and the server refuses to start without one.
image_env="$(docker image inspect --format '{{join .Config.Env "\n"}}' verily-kit:local)"
if ! grep -qx 'VERILY_EVIDENCE_STORAGE_MODE=b2' <<<"$image_env"; then
	echo "The production image must store proof in Backblaze B2 by default." >&2
	exit 1
fi

free_port() {
	local port="$1"
	while nc -z 127.0.0.1 "$port" >/dev/null 2>&1; do
		port=$((port + 1))
	done
	echo "$port"
}

secret() {
	openssl rand -base64 "$1"
}

VERILY_POSTGRES_PORT="$(free_port 18191)"
VERILY_KIT_PORT="$(free_port 18184)"
AUTH_ENCRYPTION_KEYS="2026-12:$(secret 32 | tr '+/' '-_' | tr -d '=')"
VERILY_ABUSE_RISK_SALT="$(secret 32)"
VERILY_RECEIPT_SIGNING_PRIVATE_KEY="$(secret 32)"
VERILY_WEBHOOK_SIGNING_MASTER_KEY="$(secret 32)"
VERILY_B2_APPLICATION_KEY="$(secret 24)"
export VERILY_POSTGRES_PORT VERILY_KIT_PORT AUTH_ENCRYPTION_KEYS \
	VERILY_ABUSE_RISK_SALT VERILY_RECEIPT_SIGNING_PRIVATE_KEY \
	VERILY_WEBHOOK_SIGNING_MASTER_KEY VERILY_B2_APPLICATION_KEY
export VERILY_AUTH_ORIGIN="https://verily-image-check.example.test"
# A release server refuses to start without a mailer. Nothing is sent.
export VERILY_RESEND_API_KEY="image-check"
export VERILY_EVIDENCE_STORAGE_MODE="b2"
export VERILY_B2_ENDPOINT="https://s3.us-west-004.backblazeb2.com"
export VERILY_B2_REGION="us-west-004"
export VERILY_B2_BUCKET="verily-image-check"
export VERILY_B2_KEY_ID="image-check"

compose=(docker compose --file docker-compose.yaml
	--project-name verily-image-check --profile server)
trap '"${compose[@]}" down --volumes >/dev/null 2>&1 || true' EXIT

if ! "${compose[@]}" up --detach --no-build server; then
	"${compose[@]}" logs >&2
	echo "The production image's containers did not start." >&2
	exit 1
fi

answers() {
	curl --fail --silent --output /dev/null "http://127.0.0.1:$VERILY_KIT_PORT$1"
}

boot_started=$SECONDS
until answers /healthz && answers /readyz; do
	if [[ -z "$("${compose[@]}" ps --status running --quiet server)" ]] ||
		((SECONDS - boot_started >= 180)); then
		"${compose[@]}" logs server >&2
		echo "The production image did not become healthy and ready." >&2
		exit 1
	fi
	sleep 2
done
echo "The production image is serving /healthz and /readyz after $((SECONDS - boot_started))s."
