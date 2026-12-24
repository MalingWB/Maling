#!/bin/sh
# Git supplies the locked ref updates on stdin. Chain the user's hook without
# leaking the overlay into any Git commands that hook starts.
set -u
user_hook="$MALING_HOOKS_DIR/reference-transaction"
if test -f "$user_hook" && test -x "$user_hook"; then
    input=$(mktemp "${MALING_GUARD_MARKER}.XXXXXX") || exit 1
    trap 'rm -f "$input"' 0
    cat > "$input" || exit 1
    GIT_CONFIG_PARAMETERS="$MALING_PARENT_GIT_CONFIG" "$user_hook" "$@" < "$input" || exit $?
    exec < "$input"
fi
test "$1" = prepared || exit 0

reject() { : > "$MALING_GUARD_MARKER"; exit 1; }
saw_target=false
only_cleanup=true
saw_cleanup=false
while read -r old new ref; do
    # After moving HEAD Git separately deletes AUTO_MERGE, even for a
    # non-merge commit. This is not another publication of the candidate.
    if test "$ref" = AUTO_MERGE; then
        case "$new" in ''|*[!0]*) reject ;; esac
        saw_cleanup=true
        continue
    fi
    only_cleanup=false
    if test "$ref" = "$MALING_COMMIT_GUARD_REF"; then
        saw_target=true
    elif test "$ref" != HEAD; then
        reject
    fi
    test "$old" = "$MALING_COMMIT_GUARD_OLD_OID" || reject
    tree=$(git --no-replace-objects rev-parse --verify "$new^{tree}") || reject
    test "$tree" = "$MALING_COMMIT_GUARD_TREE" || reject
done
$saw_target || { $only_cleanup && $saw_cleanup; } || reject
