#!/bin/sh
# Which jobs a push to main need not run, as they passed on this very commit
# on its branch: tested.sh, in the job `tested` of ci.yml. For each of `test`,
# `musl` and `one-core` it writes `<job>=passed` to GITHUB_OUTPUT, and as
# `caches` those that main lacks and these jobs would have kept (caches.sh).
# It writes nothing in any doubt, and every job runs: it ends well whatever
# the API says.
#
# The last run of ci.yml that somebody started on the commit, by
# `gh workflow run CI --ref <branch>`, must have passed at its first attempt,
# with every one of its jobs: the run of a pull request tests a merge, which
# is another tree, and one with a job skipped passes too.
set -u
summary=${GITHUB_STEP_SUMMARY:-/dev/null}
runs() {
    echo "every job runs: $1" | tee -a "$summary"
    exit 0
}
api() {
    path=$1
    shift
    gh api -X GET "repos/$GITHUB_REPOSITORY/actions/$path" "$@" -f per_page=100
}
[ "$GITHUB_EVENT_NAME" = push ] || runs "only a push has a branch's run before it"

found=$(api workflows/ci.yml/runs -f event=workflow_dispatch -f "head_sha=$GITHUB_SHA") || runs "the runs cannot be read"
run=$(printf %s "$found" | jq -er --arg sha "$GITHUB_SHA" --arg repository "$GITHUB_REPOSITORY" '
    .workflow_runs | max_by(.id)
    | select(.head_sha == $sha and .event == "workflow_dispatch" and .head_repository.full_name == $repository
        and .status == "completed" and .conclusion == "success" and .run_attempt == 1)
    | "\(.id) \(.head_branch)"') || runs "no run of $GITHUB_SHA on a branch passed at its first attempt"
id=${run%% *} branch=${run#* }

# The job `caches` is skipped where main lacks none, as in every run of a branch.
jobs=$(api "runs/$id/attempts/1/jobs") || runs "the jobs of the run $id cannot be read"
printf %s "$jobs" | jq -e '
    (.jobs | length) > 0 and .total_count == (.jobs | length) and all(.jobs[]; .conclusion == "success"
        or .conclusion == "skipped" and (.name == "caches" or (.name | startswith("caches ("))))' \
    > /dev/null || runs "not every job of the run $id passed"

for job in test musl one-core; do
    echo "$job=passed" >> "$GITHUB_OUTPUT"
    echo "\`$job\` passed on this commit in [the run of $branch]($GITHUB_SERVER_URL/$GITHUB_REPOSITORY/actions/runs/$id)" |
        tee -a "$summary"
done

# Those jobs keep the caches of cargo's builds, and a branch reads its own and
# main's alone. Main lacks the ones the branch had to write, as after a change
# to Cargo.lock, and those GitHub let go of for others: the job `caches`
# builds them, without a test, or every new branch would build from nothing.
# With no answer it builds them all. The jobs that always run keep the
# runtime's caches.
kept() {
    api caches -f "ref=refs/heads/$1" -f key=v0-rust- |
        jq -ce 'select(.total_count == (.actions_caches | length)) | [.actions_caches[].key]'
}
wrote=$(kept "$branch") && main=$(kept main) || wrote='' main=''
lacks=$("$(dirname "$0")/caches.sh" | while read -r key os; do
    jq -en --arg key "v0-rust-$key-" --argjson wrote "${wrote:-null}" --argjson main "${main:-null}" '
        def of: map(select(startswith($key)));
        $main != null and ($main | of) != [] and ($wrote | of) - $main == []' > /dev/null ||
        printf '{"key":"%s","os":"%s"},' "$key" "$os"
done)
if [ -n "$lacks" ]; then
    echo "caches=[${lacks%,}]" >> "$GITHUB_OUTPUT"
    echo "main lacks these caches, or they cannot be read, and \`caches\` builds them: ${lacks%,}" | tee -a "$summary"
fi
