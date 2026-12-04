case - in [a"-"c]) echo quote ;; *) echo no-quote ;; esac
case '*' in [\*]) echo escape ;; *) echo no-escape ;; esac
case x in [\!x]) echo bang ;; *) echo no-bang ;; esac
r=a-c
case b in [$r]) echo var ;; *) echo no-var ;; esac
case b in [a"-"c]) echo wrong ;; *) echo not-a-range ;; esac
case b in [!a]) echo negated ;; esac
p='\*'
case '*' in $p) echo star ;; *) echo no-star ;; esac
case ab in $p) echo wrong ;; *) echo literal ;; esac
case 'a?' in "a?") echo quoted-q ;; esac
case ab in "a?") echo wrong ;; a?) echo glob-q ;; esac
