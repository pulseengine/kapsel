# An empty `$()` has no status: neither the command before it nor `$()`
# itself decides, an earlier or later `$(...)` does.
test -f no-such-file
X=$() > out
echo "$?"
test -f no-such-file
X=$() > out && echo ran
X=$(false)$() > out
echo "$?"
X=$(false) Y=$() > out
echo "$?"
X=$() Y=$(false) > out
echo "$?"
