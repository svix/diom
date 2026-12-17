#!/usr/bin/env sh
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)

status=0
for name in diomclusters diomtasks; do
    schema=$(jq '{
  "openapi": "3.1.0",
  "info": {"title": (.spec.names.kind + " CRD"), "description": (.spec.names.kind + " CRD schema"), "version": "0.0.0"},
  "paths": {},
  "components": {
    "schemas": (.spec.versions | map({(.name): .schema.openAPIV3Schema}) | add // {})
  }
}' "$root/infra/helm-diom/charts/crds/crds/$name.json")
    printf '%s\n' "$schema" | docker run --rm -i \
        -v "$root":/work:ro \
        docker.io/dshanley/vacuum:v0.32.0 lint \
        /dev/stdin \
        --fail-severity error \
        --ruleset infra/operator/.vacuum.yaml \
        --min-score 0 \
        "$@" || status=1
done
exit "$status"
