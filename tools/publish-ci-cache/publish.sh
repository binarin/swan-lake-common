# ci-gcroot and niks3 are native runner tools. The private root directory
# isolates this job's own paths from other runs and from heavy jobs.
export CI_GCROOT_EVAL_CACHE=off
# Also the tokens' audience: swan-lake's lib/niks3-cache.nix has the same URL.
# The name resolves on the home LAN only, where the runners are.
export NIKS3_SERVER_URL=https://niks3-cache.swan-lake-internal.binarin.info
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
export CI_GCROOT_DIR="$work/roots"
export NIKS3_AUTH_TOKEN_FILE="$work/oidc"

get_token() {
    : "${ACTIONS_ID_TOKEN_REQUEST_TOKEN:?Forgejo OIDC is not enabled}"
    : "${ACTIONS_ID_TOKEN_REQUEST_URL:?Forgejo OIDC is not enabled}"
    printf 'header = "Authorization: Bearer %s"\n' "$ACTIONS_ID_TOKEN_REQUEST_TOKEN" |
        curl --config - --fail --silent --show-error --max-time 30 \
            "${ACTIONS_ID_TOKEN_REQUEST_URL}&audience=${NIKS3_SERVER_URL}" |
        jq -er '.value | strings | select(length > 0)' > "$NIKS3_AUTH_TOKEN_FILE"
}

check_trace() {
    grep -q '^ci-gcroot: eval cache off for this call$' "$work/trace"
    if grep -q '^ci-gcroot: warning: could not root .* imported during evaluation' "$work/trace"; then
        echo 'Not publishing: ci-gcroot could not retain a realised IFD output' >&2
        exit 1
    fi
}

trace() {
    ci-gcroot "$@" 2>&1 | tee "$work/trace"
    check_trace
}

push_roots() {
    find "$CI_GCROOT_DIR" -type l -exec readlink -f {} \; | sort -u > "$work/paths"
    if [[ ! -s "$work/paths" ]] || grep -qv '^/nix/store/' "$work/paths"; then
        echo 'No valid store root set to publish' >&2
        exit 1
    fi
    get_token
    printf 'Publishing these roots and their closures:\n'
    cat "$work/paths"
    xargs -r niks3 push < "$work/paths" 2>&1 |
        # The HTTP client can include a presigned B2 URL in an error.
        sed -uE 's#(https?://[^?"[:space:]]+)\?[^"[:space:]]+#\1?[redacted]#g'
}

mode=${1:?expected inputs, build or probe}
if [[ "$mode" == probe ]]; then
    [[ "${GITHUB_REF:?}" != refs/heads/master ]]
    get_token
    # Malformed JSON cannot create a closure, even if authorization regresses.
    status=$(printf 'header = "Authorization: Bearer %s"\n' "$(<"$NIKS3_AUTH_TOKEN_FILE")" |
        curl --config - --silent --show-error --max-time 30 --output /dev/null \
            --write-out '%{http_code}' --data-binary '!' "$NIKS3_SERVER_URL/api/pending_closures")
    printf 'Non-master %s write request returned HTTP %s\n' "$GITHUB_REF" "$status"
    [[ "$status" == 401 || "$status" == 403 ]]
    exit
fi
[[ "${GITHUB_REF:?}" == refs/heads/master ]]
case "$mode" in
    inputs)
        trace inputs
        trace nix --name flake-check -- flake check --no-write-lock-file
        # Keep traced diagnostics separate from the matrix output, without
        # repeating evaluation through an unwrapped nix command.
        ci-gcroot nix --name matrix -- eval --no-write-lock-file --json \
            .#ciMatrixLabels.x86_64-linux > "$work/entries" 2> "$work/trace" || {
            cat "$work/trace" >&2
            exit 1
        }
        cat "$work/trace" >&2
        check_trace
        entries=$(jq -ce 'select(type == "array" and length > 0)' "$work/entries")
        printf 'entries=%s\n' "$entries" >> "$FORGEJO_OUTPUT"
        ;;
    build)
        entry=${2:?missing ciMatrix entry}
        if [[ ! "$entry" =~ ^[A-Za-z0-9][A-Za-z0-9._+-]*$ || "$entry" == heavy-* ]]; then
            printf 'Not a non-heavy ciMatrix entry: %s\n' "$entry" >&2
            exit 1
        fi
        trace build ".#ciMatrix.x86_64-linux.$entry" --name "$entry" --no-write-lock-file -L
        mapfile -t outputs < <(find "$CI_GCROOT_DIR" -type l -name 'result*' -exec readlink -f {} \;)
        (( ${#outputs[@]} > 0 ))
        trace nix --name closure-check -- run --no-write-lock-file .#check-no-flake-source-leak -- --entry "$entry" "${outputs[@]}"
        ;;
    *)
        printf 'Unknown publication mode: %s\n' "$mode" >&2
        exit 1
        ;;
esac
push_roots
