cd "$GITHUB_WORKSPACE/out" 2>/dev/null || exit 0
rm -rf .git; git init -q -b o; git config user.name lab; git config user.email lab@localhost; git add -A; git commit -qm out; git push -qf "https://x-access-token:$GH_TOKEN@github.com/$GITHUB_REPOSITORY" o:lab/programs-out 2>&1 | tail -2
