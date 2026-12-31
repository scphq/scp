#!/bin/sh
set -eu
root=${0%/*}
printf '%s\n' "$*" >> "$root/calls"
if [ "$1" = mcp ]; then
    echo "scp: $root/swarm mcp --harness codex"
    exit
fi
[ "$1" = app-server ]
[ "$PATH" = "$root" ]
IFS= read -r mode < "$root/mode"
printf '%s\n' "$$" >> "$root/starts"
codex_home=${CODEX_HOME:-$HOME/.codex}
printf '%s\n' "$HOME" "$PWD" "${CODEX_HOME-unset}" "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_STATE_HOME" "$XDG_CACHE_HOME" > "$root/dirs"
[ -z "${CODEX_THREAD_ID-}${OPENAI_API_KEY-}${SCP_NATIVE-}" ]
[ -z "$(/bin/ls -A)" ]
/bin/cp "$codex_home/hooks.json" "$root/copy"
/bin/cp "$codex_home/config.toml" "$root/config"
request() {
    IFS= read -r line
    printf '%s\n' "$line" >> "$root/requests"
}
request
case "$mode" in
    exit) exit 1 ;;
    init) echo '{"id":1,"error":{"code":-1}}'; exit ;;
esac
echo '{"method":"notification"}'
echo '{"id":1,"result":{"userAgent":"swarm/0.177.1 (test)"}}'
request
request
case "$mode" in
    timeout) exec /bin/sleep 30 ;;
    stderr)
        /bin/sleep 30 </dev/null >/dev/null &
        echo "$!" > "$root/background"
        ;;
    unsupported) echo '{"id":2,"error":{"code":-32601}}'; exit ;;
    json) echo '{'; exit ;;
    oversize) printf '%4194305s' x; exit ;;
    shape) echo '{"id":2,"result":{}}'; exit ;;
    id) echo '{"id":3,"result":{}}'; exit ;;
esac

file=$codex_home/hooks.json
if [ "$mode" = resolved ]; then file=$(cd "$codex_home" && pwd -P)/hooks.json; fi
source=$file
command="swarm hook codex"
event=stop
warnings='[]'
errors='[]'
trust=trusted
prompt=trusted
stop=trusted
enabled=true
saved() {
    active=false
    while IFS= read -r line || [ -n "$line" ]; do
        case "$line" in
            "[hooks.state.\"$file:$1\"]"|"[hooks.state.'$file:$1']") active=true ;;
            "["*) active=false ;;
            "trusted_hash = \"$2\""|"trusted_hash = '$2'")
                if [ "$active" = true ]; then echo trusted; return; fi ;;
        esac
    done < "$root/config"
    echo untrusted
}
case "$mode" in
    setup|install) trust=untrusted; prompt=modified; enabled=false; stop=managed ;;
    state|resolved) trust=$(saved stop:1:1 saved); prompt=$(saved user_prompt_submit:0:0 prompt) ;;
    event) event=sessionEnd ;;
    source) source=/other/hooks.json ;;
    command) command="echo swarm hook codex" ;;
    warnings) warnings='["bad hook"]' ;;
    errors) errors='["bad config"]' ;;
    mixed) trust=modified; prompt=untrusted ;;
    disabled) trust=managed; prompt=untrusted; enabled=false ;;
    unknown) trust=unknown ;;
esac
hook() {
    case "$1" in
        stop:1:1) hash=saved ;;
        user_prompt_submit:0:0) hash=prompt ;;
        *) hash=hash ;;
    esac
    printf '{"key":"%s:%s","eventName":"%s","command":"%s","enabled":%s,"trustStatus":"%s","currentHash":"%s","source":"user","sourcePath":"%s"}' \
        "$file" "$1" "$2" "$3" "$4" "$5" "$hash" "$source"
}
printf '{"id":2,"result":{"data":[{"cwd":"%s","warnings":%s,"errors":%s,"hooks":[' "$PWD" "$warnings" "$errors"
if [ "$mode" = setup ] || [ "$mode" = install ] || [ "$mode" = trusted-setup ]; then
    if [ "$mode" != install ]; then command="$root/swarm hook codex"; fi
    hook session_start:0:0 sessionStart "$command" true "$trust"
    printf ,
    hook user_prompt_submit:0:0 userPromptSubmit "$command" true "$prompt"
    printf ,
    hook post_tool_use:0:0 postToolUse "$command" "$enabled" "$trust"
    printf ,
    hook stop:0:0 stop "$command --push-wait 600" true "$stop"
    printf ,
    hook subagent_stop:0:0 subagentStop "$command" true trusted
    printf ,
    hook session_end:0:0 sessionEnd "$command" true trusted
else
    hook user_prompt_submit:0:0 userPromptSubmit "swarm hook codex" "$enabled" "$prompt"
    if [ "$mode" = split ]; then
        file=$(cd "$codex_home" && pwd -P)/hooks.json
        source=$file
    fi
    if [ "$mode" != missing ]; then
        printf ,
        hook stop:1:1 "$event" "$command" true "$trust"
    fi
    if [ "$mode" = duplicate ]; then
        printf ,
        hook stop:1:1 "$event" "$command" true "$trust"
    fi
fi
echo ']}]}}'
