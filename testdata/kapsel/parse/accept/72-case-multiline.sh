case "$mode" in
  (build | test)
    echo run
    ;;
  '')
    ;;
  *)
    echo other
esac
