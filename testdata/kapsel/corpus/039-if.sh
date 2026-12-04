printf "a\n" > a.txt
if test -f a.txt; then echo has-a; else echo no-a; fi
if test -f b.txt; then echo has-b; elif test -f a.txt; then echo elif-a; else echo none; fi
if test -f b.txt; then echo has-b; fi
echo "no branch: $?"
if ! test -f b.txt; then echo not-b; fi
if test -f a.txt && test -f b.txt; then echo both; else echo not-both; fi
for f in a.txt b.txt c.txt; do
  if test -f "$f"; then echo "file $f"; elif test "$f" = b.txt; then echo "missing b"; else echo "other $f"; fi
done
if test -f a.txt; then
  if grep -q a a.txt; then echo nested; fi
fi
