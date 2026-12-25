I() { apt-get install -y --no-install-recommends "$@" 2>&1 | grep -E "Need to get|^E:"; apt-get clean; }; T() { local t=$(date +%s.%N); timeout 300 "${@:2}"; echo "@@ $1 exit $? in $(python3 -c "import time;print(round(time.time()-$t,1))") s"; }
I libreoffice-calc libreoffice-writer
printf 'a,b\n1,2\n3,4\n' > a.csv; T xlsx soffice --headless --convert-to xlsx a.csv; T pdf soffice --headless --convert-to pdf --outdir . a.xlsx; mv a.pdf out.pdf && echo "@@ pdf made"
