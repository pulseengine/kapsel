i=0
while [ "$i" -lt 5 ]; do
  echo "step $i"
  i=$((i + 1))
done
echo "x=$((x = 4))"
echo "then $x"
x=2
echo "$((x += 3)) $((x *= 2)) $((x -= 1)) $((x /= 2)) $((x %= 3))"
echo "x is $x"
y=1
echo "$((y <<= 4)) $((y >>= 1)) $((y |= 1)) $((y &= 7)) $((y ^= 2))"
echo "y is $y"
echo "$((z = (z = 3) + 1))"
echo "z is $z"
echo "$((0 && (w = 1)))"
echo "[$w]"
echo "$((1 || (w = 2)))"
echo "[$w]"
echo "$((1 ? (w = 3) : (w = 4)))"
echo "[$w]"
echo "$((v = 5)) $((v * 2))"
total=0
for n in 3 4 5; do total=$((total + n * n)); done
echo "sum of squares $total"
