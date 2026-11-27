#!/bin/sh
# AppLoad entry point on the reMarkable 2 (windowed qtfb mode).
# AppLoad passes QTFB_KEY in the environment; riddle draws into that window.
# Oracle settings live in oracle.env next to this script.
HERE=$(cd "$(dirname "$0")" && pwd)
if [ -f "$HERE/oracle.env" ]; then
    set -a; . "$HERE/oracle.env"; set +a
fi
# No key in oracle.env: reuse the OpenAI key kept in ~/.openai.env (chmod 600).
if [ -z "$RIDDLE_OPENAI_KEY" ] && [ -f /home/root/.openai.env ]; then
    . /home/root/.openai.env
    RIDDLE_OPENAI_KEY="$OPENAI_API_KEY"
    export RIDDLE_OPENAI_KEY
fi
cd "$HERE" || exit 1
exec "$HERE/riddle" >> /tmp/riddle.log 2>&1
