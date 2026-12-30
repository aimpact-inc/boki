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
case "$5" in
user) printf '{"id":17,"login":"fixture"}' ;;
graphql)
  [ "$(cat state)" != revoked ] || { echo >>refused; exit 1; }
  for arg in "$@"; do
    case "$arg" in
    owner=*) owner=${arg#owner=} ;;
    name=*) name=${arg#name=} ;;
    branch=*) branch=${arg#branch=refs/heads/} ;;
    esac
  done
  [ ! -e "gone-$branch" ] || {
    printf '{"data":{"viewer":{"databaseId":17},"repository":{"databaseId":42,"nameWithOwner":"%s/%s","defaultBranchRef":{"name":"main","target":{"oid":"%s"}},"requested":null}}}' "$owner" "$name" "$(cat sha)"
    exit 0
  }
  id=42
  [ "$name" != second ] || id=43
  sha=$(cat sha)
  printf '{"data":{"viewer":{"databaseId":17},"repository":{"databaseId":%d,"nameWithOwner":"%s/%s","defaultBranchRef":{"name":"main","target":{"oid":"%s"}},"requested":{"name":"%s","target":{"oid":"%s"}}}}}' "$id" "$owner" "$name" "$sha" "$branch" "$sha"
  ;;
*) exit 1 ;;
esac
