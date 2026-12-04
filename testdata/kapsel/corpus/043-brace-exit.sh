{ echo stage; exit 4; } | cat
echo "after stage: $?"
{ echo before; exit 5; }
echo never
