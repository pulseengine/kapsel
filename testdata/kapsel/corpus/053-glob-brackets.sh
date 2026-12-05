mkdir g && cd g
echo > ./-
echo > b
echo > '*'
echo > x
echo [a"-"c]
echo [\*]
r=a-c
echo [$r]
echo [\!x]
echo [a-c]
echo \[b]
echo "[b]"
echo [a"-"c]z
p='*'
echo $p
echo "$p"
for f in [a"-"c] [$r]; do echo "for $f"; done
