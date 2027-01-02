#!/usr/bin/env bash
# publish-docker.sh <build-docker dir>: pushes the multi-arch OCI image to ghcr.io/anomalyco/opencode:<version>
# without building anything (GH_TOKEN with packages: write). Stable releases also move the floating v<major>
# tag (for example v2), which tracks the newest release of that major line.
. "$(dirname "$0")/lib.sh"

image="$1/opencode-image.tar"
skopeo inspect --raw "oci-archive:$image" | jq .
if dry_run; then exit 0; fi
printf '%s' "$GH_TOKEN" | skopeo login ghcr.io --username "$GITHUB_ACTOR" --password-stdin
skopeo copy --all "oci-archive:$image" "docker://ghcr.io/anomalyco/opencode:$OPENCODE_VERSION"
# Pre-releases (x.y.z-suffix) don't move the floating tag.
if [[ "$OPENCODE_VERSION" != *-* ]]; then
  skopeo copy --all "oci-archive:$image" "docker://ghcr.io/anomalyco/opencode:v${OPENCODE_VERSION%%.*}"
fi
