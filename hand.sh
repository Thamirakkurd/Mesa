# Hands the pictures over while the test goes on.
mkdir -p out; cd out; [ -d .git ] || { git init -q; git config user.name lab; git config user.email lab@localhost; }
git add -A; git commit -qm "Pictures" --allow-empty; git push -qf "https://x-access-token:$TOKEN@github.com/$GITHUB_REPOSITORY" HEAD:refs/heads/lab/live-mesa-out
