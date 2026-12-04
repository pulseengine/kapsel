f=/usr/local/lib/libfoo.so.1.2
echo "${f##*/} ${f%/*} ${f%.so*} ${f#/usr/}"
v=a.b.c
echo "${v%.*} ${v%%.*} ${v#*.} ${v##*.}"
v=aaa
echo "${v#a} [${v##a*}] ${v%a} [${v%%a*}]"
v=abc
echo "${v#x} ${v%[bc]} ${v#?} ${v%[!c]}"
p='.*'
v=name.tar.gz
echo "${v%$p} ${v%%$p}"
ext=gz
echo "${v%.$ext}"
for f in a.txt b.md c; do echo "stem ${f%.*}"; done
