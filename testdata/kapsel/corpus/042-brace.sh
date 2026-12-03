printf "a\n" > a.txt
{ echo one; echo two; }
{ test -f missing.txt; echo "inner: $?"; }
echo "group: $?"
{ test -f missing.txt; } || echo "group failed"
{ echo x; echo y; } | sort -r
{ X=set; }
echo "kept: $X"
test -f a.txt && { echo found; cat a.txt; }
if { test -f a.txt; }; then { echo braced-then; }; fi
for f in a.txt b.txt; do { test -f "$f" && echo "has $f"; } || echo "no $f"; done
