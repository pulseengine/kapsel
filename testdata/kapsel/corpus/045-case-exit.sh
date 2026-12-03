v=stop
case $v in
  go) echo going ;;
  stop) echo stopping; exit 6 ;;
esac
echo never
