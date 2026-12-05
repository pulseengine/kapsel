mkdir r && cd r
echo a > a.txt
echo one > *.txt
X='*.txt'
echo two >> $X
Y='s p'
echo three > $Y
echo four > [a]".txt"
cat a.txt
cat '*.txt'
cat 's p'
cat '[a].txt'
cat < *.txt
