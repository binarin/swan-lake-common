# The niks3 server, also the tokens' audience: swan-lake's
# lib/niks3-cache.nix has the same URL.
# The name resolves on the home LAN only, where the runners are.
export NIKS3_SERVER_URL=https://niks3-cache.swan-lake-internal.binarin.info
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
# ci-gcroot and niks3 are native runner tools. The private root directory
# isolates this job's own paths from other runs and from heavy jobs.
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
    if ! grep -q '^ci-gcroot: eval cache off for this call$' "$work/trace"; then
        echo 'Not publishing: ci-gcroot did not run with the eval cache off, so IFD outputs may be unrooted' >&2
        exit 1
    fi
    if grep -q '^ci-gcroot: warning: could not root .* imported during evaluation' "$work/trace"; then
        echo 'Not publishing: ci-gcroot could not retain a realised IFD output' >&2
        exit 1
    fi
}

trace() {
    ci-gcroot "$@" 2>&1 | tee "$work/trace"
    check_trace
}

# Like trace, for an evaluation whose output is read: its stdout goes to $1
# and the trace to stderr, so the output needs no second, unwrapped call.
traced_eval() {
    local out=$1 name=$2
    shift 2
    ci-gcroot nix --name "$name" -- eval --no-write-lock-file "$@" > "$out" 2> "$work/trace" || {
        cat "$work/trace" >&2
        exit 1
    }
    cat "$work/trace" >&2
    check_trace
}

push_roots() {
    find "$CI_GCROOT_DIR" -type l -exec readlink -f {} \; | sort -u > "$work/paths"
    if [[ ! -s "$work/paths" ]] || grep -qv '^/nix/store/' "$work/paths"; then
        echo 'No valid store root set to publish' >&2
        exit 1
    fi
    if (( git_crypt_files > 0 )); then
        publish-ci-cache-audit closure < "$work/paths" > "$work/publishable"
        mv "$work/publishable" "$work/paths"
        if [[ ! -s "$work/paths" ]]; then
            echo 'Nothing to publish: every root holds git-crypt ciphertext'
            return 0
        fi
    fi
    if [[ -n "$dry_run" ]]; then
        printf 'Dry run on %s, nothing pushed. Would publish these roots and their closures:\n' "$GITHUB_REF"
        cat "$work/paths"
        return 0
    fi
    get_token
    printf 'Publishing these roots and their closures:\n'
    cat "$work/paths"
    xargs -r niks3 push < "$work/paths" 2>&1 |
        # The HTTP client can include a presigned B2 URL in an error.
        sed -uE 's#(https?://[^?"[:space:]]+)\?[^"[:space:]]+#\1?[redacted]#g'
}

# The derivations that building $1 would build, one per line: the dry
# run's "will be built" section, not the paths it "will be fetched".
to_build() {
    nix build --dry-run "$1^*" 2> "$work/dry-run" || {
        cat "$work/dry-run" >&2
        exit 1
    }
    awk '/^[^ ].* will be built:$/ { built = 1; next }
         /^[^ ]/ { built = 0; next }
         built && /^ +\/nix\/store\/[^ ]+\.drv$/ { print $1 }' "$work/dry-run" | sort -u
}

# A warm entry is a machine evaluated on a running common-next* set. Its
# build may fail without failing the job: the outputs it built are
# published, so a toplevel that fails late keeps the dependencies it built,
# and the derivations that failed are listed (ADR-0035). Build-time inputs
# that were fetched are left out: they are in a cache already. Its
# evaluation may fail too, as the experiment gets master's common changes
# only from the next bump (ADR-0037): that is reported, nothing is built,
# and warm_eval_failed is set.
warm_eval_failed=
warm_build() {
    local entry=$1 drv status=0
    if ! ci-gcroot nix --name "$entry" -- eval --no-write-lock-file --raw \
        ".#ciMatrixWarm.x86_64-linux.$entry.drvPath" > "$work/drv" 2> "$work/trace"; then
        cat "$work/trace" >&2
        # An evaluation error names itself; anything else is ci-gcroot's own.
        grep -q '^error:' "$work/trace" || exit 1
        warm_eval_summary "$entry" >> "$summary_file" || true
        warm_eval_failed=1
        return 0
    fi
    cat "$work/trace" >&2
    check_trace
    drv=$(<"$work/drv")
    if [[ ! "$drv" =~ ^/nix/store/[^/]+\.drv$ ]]; then
        printf 'Not a derivation: %s\n' "$drv" >&2
        exit 1
    fi
    to_build "$drv" > "$work/to-build"
    ci-gcroot build "$drv^*" --name "$entry" --keep-going -L 2>&1 |
        tee "$work/trace" || status=$?
    check_trace

    # A built toplevel is rooted as its result, whose closure holds what
    # the machine needs at run time. A failed build roots nothing, so the
    # outputs it did build are rooted first, before a collection can take
    # them (ADR-0015). Only those that no other of them refers to are
    # rooted: their closures hold the rest. nix-store --graph draws
    # "<reference>" -> "<referrer>" between base names.
    if (( status != 0 )); then
        xargs -r nix-store --query --outputs < "$work/to-build" | sort -u > "$work/outputs"
        xargs -r nix-store --check-validity --print-invalid < "$work/outputs" | sort -u > "$work/invalid"
        comm -23 "$work/outputs" "$work/invalid" > "$work/valid"
        xargs -r nix-store --query --graph < "$work/valid" |
            sed -nE 's#^"([^"]+)" -> .*#/nix/store/\1#p' | sort -u > "$work/referenced"
        local roots
        mapfile -t roots < <(comm -23 "$work/valid" "$work/referenced")
        if (( ${#roots[@]} > 0 )); then
            mkdir -p "$CI_GCROOT_DIR/warm"
            nix-store --add-root "$CI_GCROOT_DIR/warm/out" --realise "${roots[@]}" > /dev/null
        fi
        printf '%s of %s outputs to build for %s were built, under %s roots\n' \
            "$(wc -l < "$work/valid")" "$(wc -l < "$work/outputs")" "$entry" "${#roots[@]}"
    fi

    # What is still to be built: the failed derivations and those that
    # depend on one.
    to_build "$drv" > "$work/unbuilt"
    : > "$work/failed"
    : > "$work/blocked"
    local unbuilt drv_unbuilt references
    mapfile -t unbuilt < "$work/unbuilt"
    for drv_unbuilt in "${unbuilt[@]}"; do
        references=$(nix-store --query --references "$drv_unbuilt")
        if grep -qxF -f "$work/unbuilt" <<< "$references"; then
            echo "$drv_unbuilt" >> "$work/blocked"
        else
            echo "$drv_unbuilt" >> "$work/failed"
        fi
    done
    if (( status != 0 )) && [[ ! -s "$work/failed" ]]; then
        printf 'nix build of %s failed with %s, but no derivation is left unbuilt\n' "$entry" "$status" >&2
        exit 1
    fi

    if (( status == 0 )); then
        local outputs
        mapfile -t outputs < <(find "$CI_GCROOT_DIR" -type l -name 'result*' -exec readlink -f {} \;)
        (( ${#outputs[@]} > 0 ))
        trace nix --name closure-check -- run --no-write-lock-file .#check-no-flake-source-leak -- --entry "$entry" "${outputs[@]}"
    fi
    warm_summary "$entry" >> "$summary_file"
}

# The evaluation error, without the progress lines before it.
eval_error() {
    sed -n '/^error:/,$p' "$work/trace" | head -n 60 || true
}

warm_eval_summary() {
    local entry=$1
    printf '### %s: evaluation failed, nothing built\n\n```\n' "$entry"
    eval_error
    printf '```\n'
}

# Markdown for the job's summary, shown above the job's log.
warm_summary() {
    local entry=$1
    if [[ ! -s "$work/unbuilt" ]]; then
        printf '### %s: built\n' "$entry"
        return
    fi
    printf '### %s: %s derivations failed to build\n\n' "$entry" "$(wc -l < "$work/failed")"
    sed "s/.*/- \`&\`/" "$work/failed"
    if [[ -s "$work/blocked" ]]; then
        printf '\n%s more were not built because a dependency failed; the log lists them.\n' \
            "$(wc -l < "$work/blocked")"
    fi
}

# Ends the log, after the push, so that the list is where a reader of the
# log looks first.
warm_report() {
    local entry=$1
    if [[ ! -s "$work/unbuilt" ]]; then
        printf '==== %s: built ====\n' "$entry"
        return
    fi
    if [[ -s "$work/blocked" ]]; then
        printf '==== %s: not built because a dependency failed ====\n' "$entry"
        cat "$work/blocked"
    fi
    printf '==== %s: derivations that failed to build ====\n' "$entry"
    cat "$work/failed"
    printf '==== %s: %s failed, %s not built after a failure ====\n' \
        "$entry" "$(wc -l < "$work/failed")" "$(wc -l < "$work/blocked")"
}

mode=${1:?expected inputs, build, warm-inputs, warm-build or probe}
summary_file=${FORGEJO_STEP_SUMMARY:-${GITHUB_STEP_SUMMARY:-/dev/null}}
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
# Off master, every other mode is a dry run: it stops before the push and
# never asks for a token.
dry_run=
[[ "${GITHUB_REF:?}" == refs/heads/master ]] || dry_run=1
# A repository with git-crypt files publishes from a locked checkout, with
# its own nix cache directory: the flake's source is then this tree, never
# an unlocked one of the same commit that another job cached by its rev.
# Before a push, publish-ci-cache-audit refuses a closure with this
# repository's tree and leaves out roots with git-crypt ciphertext.
git_crypt_files=$(publish-ci-cache-audit count)
if (( git_crypt_files > 0 )); then
    export NIX_CACHE_HOME="$work/nix-cache"
    publish-ci-cache-audit checkout
    # archive copies the source to the store; metadata may only name its path.
    publish-ci-cache-audit source "$(nix flake archive --no-write-lock-file --json | jq -er .path)"
fi
case "$mode" in
    inputs)
        trace inputs
        trace nix --name flake-check -- flake check --no-write-lock-file
        traced_eval "$work/entries" matrix --json .#ciMatrixLabels.x86_64-linux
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
    warm-inputs)
        # Lists the warm entries and publishes nothing: the inputs job has
        # published the inputs. Without entries it writes no output, so no
        # warm-build job starts.
        traced_eval "$work/entries" warm-matrix --json .#ciMatrixWarmLabels.x86_64-linux
        entries=$(jq -ce 'arrays' "$work/entries")
        if [[ "$entries" == '[]' ]]; then
            echo 'No warm entries: no common-next* set is running'
        else
            printf 'entries=%s\n' "$entries" >> "$FORGEJO_OUTPUT"
        fi
        exit 0
        ;;
    warm-build)
        entry=${2:?missing ciMatrixWarm entry}
        if [[ ! "$entry" =~ ^warm-[A-Za-z0-9_-]+$ ]]; then
            printf 'Not a ciMatrixWarm entry: %s\n' "$entry" >&2
            exit 1
        fi
        warm_build "$entry"
        if [[ -n "$warm_eval_failed" ]]; then
            printf '==== %s: evaluation failed, nothing built ====\n' "$entry"
            eval_error
            exit 0
        fi
        if [[ -n "$(find "$CI_GCROOT_DIR" -type l -print -quit 2> /dev/null)" ]]; then
            push_roots
        else
            echo 'Nothing to publish: no derivation of the entry built'
        fi
        warm_report "$entry"
        exit 0
        ;;
    *)
        printf 'Unknown publication mode: %s\n' "$mode" >&2
        exit 1
        ;;
esac
push_roots
