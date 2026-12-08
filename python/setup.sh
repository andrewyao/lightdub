#!/usr/bin/env bash
# One-time (and safe to re-run) setup of the local Whisper + Chatterbox environment used by lightdub.
set -euo pipefail
cd "$(dirname "$0")"
[ -x .venv/bin/python ] || uv venv .venv --python 3.11
uv pip install --python .venv/bin/python -r requirements.txt
# RNNoise model for ffmpeg's arnndn noise suppressor (used when "Reduce background noise" is on).
mkdir -p models
[ -s models/bd.rnnn ] || curl -fsSL -o models/bd.rnnn \
  https://raw.githubusercontent.com/GregorR/rnnoise-models/master/beguiling-drafter-2018-08-30/bd.rnnn
echo "done: $(pwd)/.venv"
