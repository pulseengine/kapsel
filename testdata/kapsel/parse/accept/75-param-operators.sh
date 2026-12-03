echo "${a:-x}" ${b-y} ${c:=z} "${d=w}" ${e:?unset or empty} ${f?unset} "${g:+alt}" ${h+set}
echo ${v%.*} "${v%%/*}" ${v#*.} "${v##*/}" ${v%[ab]?} ${1:-one} "${u:-$d/x}"
