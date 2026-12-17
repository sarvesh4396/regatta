#!/usr/bin/env bash
# Creates the made-up repos shown in the demo: ~/src/{api,billing,docs,lib,web}, with bare remotes in ~/.remotes.
set -euo pipefail
export GIT_AUTHOR_NAME=Sam GIT_AUTHOR_EMAIL=sam@example.com GIT_COMMITTER_NAME=Sam GIT_COMMITTER_EMAIL=sam@example.com
git config --global init.defaultBranch main
git config --global advice.detachedHead false
mkdir -p ~/src ~/.remotes

commit() { # $1 = repo folder, $2 = file, $3 = message
  echo "$3" >> "$1/$2"
  git -C "$1" add . && git -C "$1" commit -qm "$3"
}
for repo in api billing docs lib web; do
  git init -q --bare ~/.remotes/$repo.git
  git clone -q ~/.remotes/$repo.git ~/src/$repo 2>/dev/null
  commit ~/src/$repo README.md "Start $repo"
  git -C ~/src/$repo push -q -u origin main
done

# web is behind its upstream.
git clone -q ~/.remotes/web.git ~/.upstream
commit ~/.upstream nav.ts "Add a search box"
commit ~/.upstream nav.ts "Fix keyboard focus in the menu"
git -C ~/.upstream push -q
git -C ~/src/web fetch -q

# api is on a feature branch with an unpushed commit and local changes.
git -C ~/src/api switch -qc rate-limit
git -C ~/src/api push -q -u origin rate-limit
commit ~/src/api limit.go "Add a rate limiter"
echo "burst = 20" >> ~/src/api/limit.go
echo "package api" > ~/src/api/limit_test.go

# billing has local changes.
echo "Invoices are sent on the 1st." >> ~/src/billing/README.md
