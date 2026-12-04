empty=
set=value
echo "${unset:-d1} ${empty:-d2} ${set:-d3}"
echo "${unset-d4} [${empty-d5}] ${set-d6}"
echo "${unset:+a1}|${empty:+a2}|${set:+a3}"
echo "${unset+b1}|${empty+b2}|${set+b3}"
echo "${new:=assigned}"
echo "$new"
echo "[${empty=kept}]"
echo "[$empty]"
echo "${empty:=filled}"
echo "$empty"
dir=/srv
echo "${base:-$dir/data}"
for w in ${unset:-one two three}; do echo "word $w"; done
for w in "${unset:-one two three}"; do echo "field $w"; done
echo "${1:-no args} ${#}"
n=12345
echo "len ${#n} ${#unset} ${#empty}"
