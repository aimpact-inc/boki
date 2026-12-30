#!/bin/sh
set -eu
[ "$1" = api ] && [ "$2" = --hostname ] && [ "$3" = github.com ] && [ "$4" = --include ] || exit 1
cd "${0%/*}"
[ ! -e hook ] || . ./hook
case "$(cat state)" in
login) printf 'HTTP/2.0 401 Unauthorized\r\n\r\n'; exit 1 ;;
offline) echo >>refused; exit 1 ;;
limited) printf 'HTTP/2.0 429 Too Many Requests\r\n\r\n'; exit 1 ;;
esac
# One pull request, from a branch of `hub.git`. What a file `pull-*` says overrides what is here.
hub_tip() { /usr/bin/git --git-dir=hub.git rev-parse -q --verify "refs/heads/$1" || :; }
pull_is() { cat "pull-$1" 2>/dev/null || printf %s "$2"; }
if [ "$5" = --method ]; then
  body=$(cat)
  printf '%s %s\n' "$6" "$7" >>written
  mode=$(pull_is "$6" ok)
  status=201
  case "$mode $6" in
  refused*) status=422 ;;
  broken*) status=502 ;;
  *POST)
    head=$(printf %s "$body" | /usr/bin/sed -n 's/.*"head":"\([^"]*\)".*/\1/p')
    if [ -z "$(hub_tip "$head")" ] || [ -e pull ] && [ "$(pull_is state OPEN)" = OPEN ]; then
      status=422
    else
      printf %s "$body" >sent
      printf %s "$head" >pull
      rm -f pull-state
    fi
    ;;
  *PUT)
    status=200
    head=$(hub_tip "$(cat pull)")
    case "$body" in
    *"\"sha\":\"$head\""*) printf %s "$head" >pull-head; printf MERGED >pull-state; printf %s "$body" >merged ;;
    *) status=409 ;;
    esac
    ;;
  esac
  [ "$mode" != lost ] || exit 1
  printf 'HTTP/2.0 %s Answer\r\n\r\n{}' "$status"
  [ "$status" -lt 300 ] || exit 1
  exit 0
fi
printf 'HTTP/2.0 200 OK\r\n\r\n'
viewer=17
[ "$(cat state)" != account-b ] || viewer=18
case "$5" in
user) printf '{"id":%d,"login":"fixture"}' "$viewer" ;;
graphql)
  [ "$(cat state)" != revoked ] || { echo >>refused; exit 1; }
  if [ "$(cat state)" = changed-viewer ]; then
    echo '{"data":{"viewer":{"databaseId":18},"repository":null}}'
    exit 0
  fi
  number=
  branch=
  pull=
  head=
  for arg in "$@"; do
    case "$arg" in
    owner=*) owner=${arg#owner=} ;;
    name=*) name=${arg#name=} ;;
    branch=*) branch=${arg#branch=refs/heads/} ;;
    number=*) number=${arg#number=} ;;
    pull=*) pull=${arg#pull=} ;;
    head=*) head=${arg#head=} ;;
    esac
  done
  [ ! -e "gone-$branch" ] || {
    printf '{"data":{"viewer":{"databaseId":%d},"repository":{"databaseId":42,"nameWithOwner":"%s/%s","defaultBranchRef":{"name":"main","target":{"oid":"%s"}},"requested":null}}}' "$viewer" "$owner" "$name" "$(cat sha)"
    exit 0
  }
  [ "$(cat state)" != revoked-first ] || [ "$name" != first ] || exit 1
  id=42
  [ "$name" != second ] || id=43
  if [ -n "$number" ]; then
    object=
    actual=$id
    kind=Issue
    case "$number" in
    12) kind=PullRequest ;;
    13) actual=99 ;;
    14) object=null ;;
    esac
    if [ -z "$object" ]; then
      object=$(printf '{"__typename":"%s","id":"node-%d-%d","number":%d,"repository":{"databaseId":%d}}' "$kind" "$actual" "$number" "$number" "$actual")
    fi
    printf '{"data":{"viewer":{"databaseId":%d},"repository":{"databaseId":%d,"issueOrPullRequest":%s}}}' "$viewer" "$id" "$object"
    exit 0
  fi
  if [ -n "$pull$head" ]; then
    tip=$(hub_tip "$branch")
    there=null
    [ -z "$tip" ] || there=$(printf '{"target":{"oid":"%s"}}' "$tip")
    state=$(pull_is state OPEN)
    [ "$state" = OPEN ] || tip=$(pull_is head "$tip")
    base=$(pull_is base main)
    printf '{"data":{"viewer":{"databaseId":%d},"repository":{"databaseId":%d,"head":%s,' "$viewer" "$id" "$there"
    if [ -n "$head" ]; then
      [ ! -e pull ] || printf '%s' "$(printf '"pullRequests":{"nodes":[{"number":7,"state":"%s","isCrossRepository":false,"baseRefName":"%s","headRefOid":"%s"}]}}}}' "$state" "$base" "$tip")"
      [ -e pull ] || printf '"pullRequests":{"nodes":[]}}}}'
      exit 0
    fi
    [ "$pull" = 7 ] || exit 1
    merged=null
    [ "$state" != MERGED ] || merged=$(printf '{"oid":"%s"}' "$tip")
    printf '"viewerPermission":"%s","viewerDefaultMergeMethod":"SQUASH","pullRequest":{"number":7,"state":"%s","isDraft":%s,"isCrossRepository":false,"headRefName":"%s","headRefOid":"%s","baseRefName":"%s","mergeStateStatus":"%s","reviewDecision":%s,"mergeCommit":%s,"reviewThreads":{"totalCount":%s,"nodes":[%s]},"commits":{"nodes":[{"commit":{"oid":"%s","statusCheckRollup":%s}}]}}}}}' \
      "$(pull_is permission WRITE)" "$state" "$(pull_is draft false)" "$(cat pull)" "$tip" "$base" "$(pull_is status CLEAN)" "$(pull_is review null)" "$merged" "$(pull_is thread-count 0)" "$(pull_is threads '')" "$tip" "$(pull_is checks null)"
    exit 0
  fi
  sha=$(cat sha)
  printf '{"data":{"viewer":{"databaseId":%d},"repository":{"databaseId":%d,"nameWithOwner":"%s/%s","defaultBranchRef":{"name":"main","target":{"oid":"%s"}},"requested":{"name":"%s","target":{"oid":"%s"}}}}}' "$viewer" "$id" "$owner" "$name" "$sha" "$branch" "$sha"
  ;;
*) exit 1 ;;
esac
