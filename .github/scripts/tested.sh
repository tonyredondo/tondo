#!/bin/sh
# Which jobs a push to main need not run, as they passed on this very commit
# on its branch: tested.sh, in the job `tested` of ci.yml. For each of `test`,
# `musl` and `one-core` it writes `<job>=passed` to GITHUB_OUTPUT. It writes
# nothing in any doubt, and the job runs: it ends well whatever the API says.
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

jobs=$(api "runs/$id/attempts/1/jobs") || runs "the jobs of the run $id cannot be read"
printf %s "$jobs" | jq -e '
    (.jobs | length) > 0 and .total_count == (.jobs | length) and all(.jobs[]; .conclusion == "success")' \
    > /dev/null || runs "not every job of the run $id passed"

# The caches of cargo's builds that this job wrote on the branch are those
# main had not, as after a change to Cargo.lock, or once GitHub let go of
# them for others. A branch reads its own and main's alone, so without them
# on main every new branch would build from nothing: the job runs, and writes
# them. The runtime's caches are kept by jobs that always run.
kept() {
    api caches -f "ref=refs/heads/$2" -f "key=v0-rust-$1-" |
        jq -ce 'select(.total_count == (.actions_caches | length)) | [.actions_caches[].key]'
}
for job in test musl one-core; do
    if wrote=$(kept "$job" "$branch") && main=$(kept "$job" main) &&
        jq -en --argjson wrote "$wrote" --argjson main "$main" '$wrote - $main == []' > /dev/null; then
        echo "$job=passed" >> "$GITHUB_OUTPUT"
        echo "\`$job\` passed on this commit in [the run of $branch]($GITHUB_SERVER_URL/$GITHUB_REPOSITORY/actions/runs/$id)" |
            tee -a "$summary"
    else
        echo "\`$job\` runs: main has not the caches it wrote on $branch, or they cannot be read" | tee -a "$summary"
    fi
done
