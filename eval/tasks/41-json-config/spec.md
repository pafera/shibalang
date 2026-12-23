# Round-trip a JSON config

Read all of standard input. Each non-empty line is a JSON object describing a server config, with these members:

- `"server-name"`: a string, required;
- `"port"`: an integer, optional, `8080` when missing;
- `"debug"`: a boolean, optional, `false` when missing;
- `"owner"`: a string, optional.

Other members are ignored. Strings in the input hold no backslashes or quotes. Whitespace between tokens is allowed.

For each line, parse it into a config and write the config back as compact JSON (no whitespace) with the members in the order `server-name`, `port`, `debug`, `owner`. `port` and `debug` are always written, and `owner` is left out when it is absent. Then parse that output again, write it again, and append ` roundtrip=true` to the printed line if the second output equals the first, else ` roundtrip=false`.

A line that is not valid JSON, or is missing `server-name`, or has a member of the wrong type, prints `error` instead.

Output nothing else.
