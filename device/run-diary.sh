#!/bin/sh
# Starts ghostwriter as Tom Riddle's diary. Key lives in ~/.openai.env (chmod 600).
cd /home/root/ghostwriter || exit 1
. /home/root/.openai.env
export OPENAI_REASONING_EFFORT="${DIARY_EFFORT:-high}"
export OPENAI_SERVICE_TIER="${DIARY_TIER:-priority}"
exec ./ghostwriter --model "${DIARY_MODEL:-gpt-6-luna}" --prompt riddle.json --no-keyboard --trigger-corner LR --no-select-pen "$@"
