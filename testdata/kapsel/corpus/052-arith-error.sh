d=0
echo "safe $((d && 1 / d)) $((d ? 1 / d : 7))"
out=$(echo "$((5 / d))")
echo "division by zero status $? [$out]"
bad=abc
out=$(echo "$((bad + 1))")
echo "not a number status $?"
echo before
echo "$((5 % d))"
echo never
