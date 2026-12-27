#!/bin/bash
# Builds the two programs of the film with a checkout of Bloodshot: build.sh PATH_TO_BLOODSHOT
set -e; cd "$(dirname "$0")"; HERE=$PWD
cp glide_*.blood "$1/src/examples/flagship/"; cd "$1"
for f in glide_set glide_film; do $RUN ./scripts/bloodshot build $f; cp target/$f "$HERE/"; done
