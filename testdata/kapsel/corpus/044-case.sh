for x in build test deploy.sh other "two words" "" 'a*b' abc; do
  case $x in
    build|test) echo "task $x" ;;
    *.sh) echo "script $x" ;;
    "two words") echo "quoted $x" ;;
    '') echo empty ;;
    'a*b') echo "literal star" ;;
    a*) echo "glob $x" ;;
    *) echo "other $x" ;;
  esac
done
case foo in bar) echo no ;; esac
echo "no match: $?"
false
case x in x) ;; esac
echo "empty branch: $?"
case x in x) false ;; esac
echo "last command: $?"
p='f*'
case foo in $p) echo "unquoted pattern" ;; esac
case foo in "$p") echo no ;; *) echo "quoted pattern" ;; esac
case "$(echo hello)" in h*) echo captured ;; esac
case b in [abc]) echo bracket ;; esac
case 'x y' in x\ y) echo escaped ;; esac
