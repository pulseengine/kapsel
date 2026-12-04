present=yes
echo "${present:?not shown}"
out=$(echo "${missing:?is required}")
echo "subshell status $? [$out]"
empty=
echo "${empty?set but empty is fine}ok"
echo before
echo "${missing:?stops here}"
echo never
