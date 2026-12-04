printf "a\n" > a.txt
if test -f a.txt; then grep -q zzz a.txt; fi
echo "body status: $?"
if test -f b.txt; then echo has-b; else grep -q zzz a.txt; fi
echo "else status: $?"
if test -f b.txt; then echo has-b; elif test -f c.txt; then echo has-c; fi
echo "none taken: $?"
if grep -q zzz a.txt; then echo found; fi && echo "and after if"
