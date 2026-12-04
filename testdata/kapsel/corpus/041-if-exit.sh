printf "x\n" > x.txt
if test -f missing.txt; then echo no; elif test -f x.txt; then echo before; exit 3; fi
echo never
