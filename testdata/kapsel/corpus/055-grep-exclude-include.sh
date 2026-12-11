# REQ-KS-070: grep -r --exclude-dir and --include, as GNU grep has them.
mkdir src src/target target target/debug node_modules node_modules/x
echo 'alpha src' > src/a.rs
echo 'alpha txt' > src/a.txt
echo 'alpha nested' > src/target/n.rs
echo 'alpha out' > target/debug/o.rs
echo 'alpha dep' > node_modules/x/i.js
grep -rn alpha . | sort
grep -rn --exclude-dir=target alpha . | sort
grep -rn --exclude-dir=target --exclude-dir node_modules alpha . | sort
grep -r --include='*.rs' alpha src | sort
grep -rl --include '*.rs' --exclude-dir=target alpha . | sort
grep -r --exclude-dir=src alpha src; echo $?
