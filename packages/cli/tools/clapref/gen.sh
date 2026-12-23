#!/bin/bash
# Usage: gen.sh CLAPREF_BIN CASES > fixture. One case per line: `spec|args`.
bin=$1
while IFS='|' read -r spec args; do
  read -r -a arr <<< "$args"
  printf '##CASE %s' "$spec"
  for a in "${arr[@]}"; do printf '\t%s' "$a"; done
  printf '\n'
  out=$(SPEC=$spec "$bin" "${arr[@]}" 2>&1; echo "##EXIT $?")
  printf '%s\n' "$out"
done < "$2"
