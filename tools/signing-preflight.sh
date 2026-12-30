#!/bin/bash
# Signing preflight for .github/workflows/release.yml: the first step of the mac and windows jobs,
# before anything is built, signed or notarized. On a tag run those jobs use the protected
# `release` environment, whose secrets only a job inside it can see, so each of them checks both
# platforms: a missing Azure group stops the mac job before it notarizes, and the other way round.
#
# Input (environment), set by the workflow from `secrets.*` presence (never the values):
#   HAS_DEVELOPER_ID, HAS_INSTALLER_ID, HAS_NOTARY_KEY, HAS_SELF_SIGN, HAS_AZURE_SIGNING,
#   HAS_SIGNPATH_SIGNING  true|false (Windows needs Azure or SignPath; SignPath wins if both)
#   HAS_SIGNPATH_MSI_EXES  separate four-program signing configuration for the Windows MSI
#   GLIDE_ALLOW_UNSIGNED   repository variable: "" or mac (docs/RELEASING.md)
#   GLIDE_UNSIGNED_WINDOWS_FOR   exact vX.Y.Z@commit approved for unsigned Windows files
#   GITHUB_EVENT_NAME, GITHUB_REF, GITHUB_OUTPUT, GITHUB_STEP_SUMMARY   from Actions
# Output: mac=… and windows=… in $GITHUB_OUTPUT: production, override or dry-run.
set -euo pipefail

out="${GITHUB_OUTPUT:-/dev/stdout}"
if [[ "${GITHUB_EVENT_NAME:-}" != push || "${GITHUB_REF:-}" != refs/tags/v* ]]; then
  echo "::warning::Dry run: macOS and Windows artifacts are not production signed or notarized."
  { echo "mac=dry-run"; echo "windows=dry-run"; } >> "$out"
  exit 0
fi

allow_mac=false allow_windows=false
IFS=', ' read -r -a allowed <<< "${GLIDE_ALLOW_UNSIGNED:-}"
for p in ${allowed[@]+"${allowed[@]}"}; do
  case "$p" in
    mac) allow_mac=true ;;
    windows) echo "::error::A blanket Windows override is no longer accepted. Scope GLIDE_UNSIGNED_WINDOWS_FOR to a tag and commit."; exit 1 ;;
    *) echo "::error::GLIDE_ALLOW_UNSIGNED='$GLIDE_ALLOW_UNSIGNED': '$p' is not mac or windows (docs/RELEASING.md)"; exit 1 ;;
  esac
done

if [[ -n "${GLIDE_UNSIGNED_WINDOWS_FOR:-}" ]]; then
  if [[ "${GITHUB_SHA:-}" =~ ^[a-f0-9]{40}$ && "$GLIDE_UNSIGNED_WINDOWS_FOR" == "${GITHUB_REF#refs/tags/}@$GITHUB_SHA" ]]; then
    allow_windows=true
  else
    echo "::error::Unsigned Windows approval does not match this tag and commit"
    exit 1
  fi
fi

docs="see docs/RELEASING.md#secrets (secrets belong in the 'release' environment)"
azure="AZURE_TENANT_ID, AZURE_CLIENT_ID, AZURE_CLIENT_SECRET, AZURE_SIGNING_ENDPOINT, AZURE_SIGNING_ACCOUNT, AZURE_CERT_PROFILE"
signpath="SIGNPATH_API_TOKEN, and the variables SIGNPATH_ORGANIZATION_ID, SIGNPATH_PROJECT_SLUG, SIGNPATH_SIGNING_POLICY_SLUG, SIGNPATH_EXES_ARTIFACT_CONFIGURATION_SLUG, SIGNPATH_MSI_ARTIFACT_CONFIGURATION_SLUG, SIGNPATH_MSI_EXES_ARTIFACT_CONFIGURATION_SLUG; final X.Y.Z tags only"
fail=0
missing=()
[[ "${HAS_DEVELOPER_ID:-}" == true ]] || missing+=("Developer ID Application (MACOS_CERT_P12, MACOS_CERT_PASSWORD)")
[[ "${HAS_INSTALLER_ID:-}" == true ]] || missing+=("Developer ID Installer (MACOS_INSTALLER_P12, MACOS_INSTALLER_PASSWORD)")
[[ "${HAS_NOTARY_KEY:-}" == true ]] || missing+=("Apple notarization (APPLE_API_KEY_P8, APPLE_API_KEY_ID, APPLE_API_ISSUER)")

if [[ ${#missing[@]} -eq 0 ]]; then
  mac=production
  [[ $allow_mac == false ]] || echo "::warning::GLIDE_ALLOW_UNSIGNED includes mac but every macOS secret is set: signing normally. Remove mac from the variable."
elif [[ $allow_mac == true ]]; then
  if [[ "${HAS_DEVELOPER_ID:-}" != true && "${HAS_SELF_SIGN:-}" != true ]]; then
    echo "::error::GLIDE_ALLOW_UNSIGNED=mac needs the self-signed certificate (MACOS_SELF_SIGN_P12, MACOS_SELF_SIGN_P12_PASSWORD) when there is no Developer ID: an ad hoc signature resets users' privacy grants on every update; $docs"
    fail=1
  fi
  mac=override
  for m in "${missing[@]}"; do
    echo "::warning::UNSIGNED RELEASE (GLIDE_ALLOW_UNSIGNED=mac): missing ${m}. macOS downloads will not be production signed or notarized."
  done
else
  for m in "${missing[@]}"; do echo "::error::Tag releases require the ${m} secrets; $docs"; done
  fail=1
fi

# An existing SignPath project must add the MSI programs before either platform signs.
if [[ "${HAS_SIGNPATH_SIGNING:-}" == true && "${HAS_SIGNPATH_MSI_EXES:-}" != true ]]; then
  echo "::error::SignPath needs SIGNPATH_MSI_EXES_ARTIFACT_CONFIGURATION_SLUG for the four MSI programs"
  exit 1
fi
if [[ "${HAS_SIGNPATH_SIGNING:-}" == true || "${HAS_AZURE_SIGNING:-}" == true ]]; then
  windows=production
  [[ "${HAS_SIGNPATH_SIGNING:-}" == true ]] && echo "Windows: signing with SignPath." || echo "Windows: signing with Azure Artifact Signing."
  [[ $allow_windows == false ]] || echo "::warning::GLIDE_UNSIGNED_WINDOWS_FOR is set but Windows signing is configured: signing normally. Remove the variable."
elif [[ $allow_windows == true ]]; then
  windows=override
  echo "::warning::UNSIGNED RELEASE (GLIDE_UNSIGNED_WINDOWS_FOR=${GLIDE_UNSIGNED_WINDOWS_FOR}): no Windows signing configured (SignPath: $signpath; or Azure Artifact Signing: $azure). Windows exes and MSI will be unsigned."
else
  echo "::error::Tag releases require Windows signing: SignPath ($signpath) or Azure Artifact Signing ($azure); $docs"
  fail=1
fi

[[ $fail == 0 ]] || exit 1
{ echo "mac=$mac"; echo "windows=$windows"; } >> "$out"
[[ -z "${GITHUB_STEP_SUMMARY:-}" ]] || echo "Signing: macOS $mac, Windows $windows" >> "$GITHUB_STEP_SUMMARY"
