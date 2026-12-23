#!/bin/sh
# The model command for shiba-eval: one DeepSeek chat call through shibacode.
#
#   shiba-eval run --model-cmd "sh $PWD/eval/deepseek-model.sh {context_file}" …
#
# The harness writes the shared context to a file and passes it here; the task
# text arrives on stdin. shibacode's own agent system prompt is replaced by
# eval/deepseek-system.md, so the answer is one fenced block and no tool calls.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
exec "${SHIBACODE:-shibacode}" \
  --prompt-file - \
  --no-session \
  --no-probe \
  --system-prompt-file "$here/deepseek-system.md" \
  --append-system-prompt-file "$1" \
  --server-url "${SHIBA_EVAL_SERVER:-https://api.deepseek.com/v1}" \
  --model "${SHIBA_EVAL_MODEL:-deepseek-flash}"
