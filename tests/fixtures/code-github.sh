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
  for arg in "$@"; do
    case "$arg" in
    owner=*) owner=${arg#owner=} ;;
    name=*) name=${arg#name=} ;;
    branch=*) branch=${arg#branch=refs/heads/} ;;
    number=*) number=${arg#number=} ;;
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
  sha=$(cat sha)
  printf '{"data":{"viewer":{"databaseId":%d},"repository":{"databaseId":%d,"nameWithOwner":"%s/%s","defaultBranchRef":{"name":"main","target":{"oid":"%s"}},"requested":{"name":"%s","target":{"oid":"%s"}}}}}' "$viewer" "$id" "$owner" "$name" "$sha" "$branch" "$sha"
  ;;
*) exit 1 ;;
esac
