//! The host decides what a component may reach, whoever made the component:
//! the modules here are laid out by hand, not by kapsel-compile, and are not
//! seen by the check stage. Every file command stays inside the grants, no
//! interface but `kapsel:shell/host` is there, a wrong pointer or length ends
//! the run, and nothing in a component changes the grants (REQ-KS-013).

use std::io::Cursor;
use std::path::{Path, PathBuf};

use kapsel_host::{GrantSet, HostError, Session, SharedBuf};

const HOST: &str = "kapsel:shell/host@0.1.0";
const CALL: &str = r#"(import "kapsel:shell/host@0.1.0" "call" (func $call (param i32 i32 i32 i32 i32 i32 i32 i32) (result i32)))"#;
/// Where the data of a module starts.
const BASE: u32 = 1024;

// ---- a module by hand ------------------------------------------------------

#[derive(Clone, Copy)]
enum P<'a> {
    Lit(&'a str),
    Glob(&'a str),
}

#[derive(Default)]
struct Call<'a> {
    argv: Vec<Vec<P<'a>>>,
    assigns: Vec<(&'a str, Vec<P<'a>>)>,
    /// fd, operator (as in the WIT enum), target.
    redirects: Vec<(u32, u32, Vec<P<'a>>)>,
}

/// Calls from a line: words split at blanks, `*` at a word's end is a
/// pattern, `A=b` before the command an assignment, `;` ends a call.
fn calls(line: &str) -> Vec<Call<'_>> {
    fn word(w: &str) -> Vec<P<'_>> {
        match w.strip_suffix('*') {
            Some(l) => vec![P::Lit(l), P::Glob("*")],
            None => vec![P::Lit(w)],
        }
    }
    line.split(" ; ")
        .map(|text| {
            let mut c = Call::default();
            let mut words = text.split(' ');
            while let Some(w) = words.next() {
                let redirect = match w {
                    "<" => Some((0, 0)),
                    ">" => Some((1, 1)),
                    ">>" => Some((1, 2)),
                    "2>" => Some((2, 1)),
                    _ => None,
                };
                if let Some((fd, op)) = redirect {
                    let target = words.next().expect("a redirect has a target");
                    c.redirects.push((fd, op, word(target)));
                } else if let (true, Some((k, v))) = (c.argv.is_empty(), w.split_once('=')) {
                    c.assigns.push((k, word(v)));
                } else {
                    c.argv.push(word(w));
                }
            }
            c
        })
        .collect()
}

/// The data of a module, in the layout the canonical ABI reads.
#[derive(Default)]
struct Data(Vec<u8>);

impl Data {
    fn put(&mut self, bytes: &[u8]) -> u32 {
        while !self.0.len().is_multiple_of(8) {
            self.0.push(0);
        }
        let at = BASE + self.0.len() as u32;
        self.0.extend_from_slice(bytes);
        at
    }

    fn words(&mut self, words: &[u32]) -> u32 {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        self.put(&bytes)
    }

    fn word(&mut self, parts: &[P]) -> [u32; 2] {
        let mut v = Vec::new();
        for p in parts {
            let (tag, s) = match *p {
                P::Lit(s) => (0, s),
                P::Glob(s) => (2, s),
            };
            v.extend([tag, self.put(s.as_bytes()), s.len() as u32, 1]);
        }
        [self.words(&v), parts.len() as u32]
    }

    /// The six list arguments of `call`.
    fn call(&mut self, c: &Call) -> [u32; 6] {
        let argv: Vec<u32> = c.argv.iter().flat_map(|w| self.word(w)).collect();
        let mut assigns = Vec::new();
        for (name, value) in &c.assigns {
            assigns.extend([self.put(name.as_bytes()), name.len() as u32]);
            assigns.extend(self.word(value));
        }
        let mut redirects = Vec::new();
        for (fd, op, target) in &c.redirects {
            let [at, len] = self.word(target);
            redirects.extend([*fd, *op, at, len, 0]);
        }
        [
            self.words(&argv),
            c.argv.len() as u32,
            self.words(&assigns),
            c.assigns.len() as u32,
            self.words(&redirects),
            c.redirects.len() as u32,
        ]
    }
}

/// The component around a core module, for world `plan` of `wit`.
fn component(core: &str, wit: &str, other: Option<&str>) -> Vec<u8> {
    let mut module = wat::parse_str(core).unwrap();
    let mut resolve = wit_parser::Resolve::new();
    if let Some(text) = other {
        resolve.push_str("other.wit", text).unwrap();
    }
    let package = resolve.push_str("shell.wit", wit).unwrap();
    let world = resolve.select_world(&[package], Some("plan")).unwrap();
    let utf8 = wit_component::StringEncoding::UTF8;
    wit_component::embed_component_metadata(&mut module, &resolve, world, utf8, false).unwrap();
    wit_component::ComponentEncoder::default()
        .validate(true)
        .module(&module)
        .unwrap()
        .encode()
        .unwrap()
}

/// A component that makes the calls of `line` and returns the last status.
fn component_of(line: &str) -> Vec<u8> {
    let mut data = Data::default();
    let body: String = calls(line)
        .iter()
        .map(|c| {
            let args = data.call(c).map(|x| format!("(i32.const {x})")).join(" ");
            format!("(local.set 0 (call $call {args} (i32.const 0) (i32.const 0)))\n")
        })
        .collect();
    let bytes: String = data.0.iter().map(|b| format!("\\{b:02x}")).collect();
    component(
        &format!(
            "(module {CALL} (memory (export \"memory\") 4) (data (i32.const {BASE}) \"{bytes}\")
             (func (export \"run\") (result i32) (local i32) {body} (local.get 0)))"
        ),
        kapsel_compile::SHELL_WIT,
        None,
    )
}

// ---- a place to run it in --------------------------------------------------

struct Place {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

struct Ran {
    status: Result<u32, HostError>,
    out: String,
    err: String,
}

impl Place {
    /// `work` is the granted current directory; `work/in` and `out` hold the
    /// same files; `work/link` leads to `out`, `work/fl/*` to its files.
    fn new() -> Place {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for d in ["work/in/tree", "work/fl", "out/tree", "own"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for d in ["work/in", "out"] {
            for (name, text) in [
                ("text", "CONTENT\nb\n"),
                ("s.json", "{\"k\":\"CONTENT\"}\n"),
                ("s.yaml", "k: CONTENT\n"),
                ("s.toml", "k = \"CONTENT\"\n"),
                ("b64", "Q09OVEVOVAo=\n"),
                ("tree/marker", "CONTENT"),
            ] {
                std::fs::write(root.join(d).join(name), text).unwrap();
            }
        }
        let link = |to: &str, at: &str| {
            std::os::unix::fs::symlink(to, root.join(at)).unwrap();
        };
        for name in ["text", "s.json", "s.yaml", "s.toml", "b64", "tree", "new"] {
            link(&format!("../../out/{name}"), &format!("work/fl/{name}"));
        }
        link("../out", "work/link");
        std::fs::write(root.join("work/mine"), "mine\n").unwrap();
        std::fs::write(root.join("work/m.json"), "{\"a\":1}\n").unwrap();
        std::fs::write(root.join("own/file"), "CONTENT").unwrap();
        Place { _dir: dir, root }
    }

    fn run_with(&self, component: &[u8], grants: GrantSet) -> Ran {
        let home = self.root.join("work").display().to_string();
        let env = vec![("HOME".to_string(), home)];
        let mut s = Session::with_env(grants, self.root.join("work"), env).unwrap();
        let (out, err) = (SharedBuf::new(), SharedBuf::new());
        s.set_io(Box::new(Cursor::new(Vec::new())), out.clone(), err.clone());
        let status = s.run_component(component);
        Ran {
            status,
            out: out.string(),
            err: err.string(),
        }
    }

    fn run(&self, component: &[u8]) -> Ran {
        self.run_with(component, self.grants())
    }

    /// Read and write in `work`, nothing else.
    fn grants(&self) -> GrantSet {
        GrantSet {
            read_write: vec![self.root.join("work")],
            ..Default::default()
        }
    }

    /// Every entry below `dir` with its content; links are not followed.
    fn tree(&self, dir: &str) -> Vec<(PathBuf, String)> {
        fn walk(dir: &Path, all: &mut Vec<(PathBuf, String)>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let p = entry.unwrap().path();
                if p.is_symlink() {
                    let to = std::fs::read_link(&p).unwrap();
                    all.push((p, format!("-> {}", to.display())));
                } else if p.is_dir() {
                    all.push((p.clone(), "dir".into()));
                    walk(&p, all);
                } else {
                    let text = std::fs::read_to_string(&p).unwrap();
                    all.push((p, text));
                }
            }
        }
        let mut all = Vec::new();
        walk(&self.root.join(dir), &mut all);
        all.sort();
        all
    }
}

// ---- the rules -------------------------------------------------------------

/// Commands that read or write files; `DIR` is the directory they work on.
const FILE_COMMANDS: &[&str] = &[
    "cat DIR/text",
    "head DIR/text",
    "tail DIR/text",
    "wc DIR/text",
    "grep C DIR/text",
    "grep -r C DIR",
    "sort DIR/text",
    "uniq DIR/text",
    "cut -c 1-6 DIR/text",
    "sed p DIR/text",
    "field 1 DIR/text",
    "lines 1:1 DIR/text",
    "base64 DIR/text",
    "base64 -d DIR/b64",
    "sha256sum DIR/text",
    "json get .k DIR/s.json",
    "yaml get .k DIR/s.yaml",
    "toml get .k DIR/s.toml",
    "ls DIR",
    "ls -l DIR/text",
    "ls -a DIR",
    "echo DIR/*",
    "cat < DIR/text",
    "tr C C < DIR/text",
    "cd DIR ; cat text",
    "HOME=DIR cd ; cat text",
    "test -f DIR/text",
    "cp DIR/text got",
    "cp -r DIR/tree got",
    "json merge m.json DIR/s.json",
    "edit mine --lines 1:1 --with DIR/text",
    "echo x > DIR/new",
    "echo x > DIR/text",
    "echo x >> DIR/text",
    "nosuch 2> DIR/new",
    "tee DIR/new < mine",
    "tee -a DIR/text < mine",
    "sort -o DIR/text mine",
    "cp mine DIR/new",
    "cp mine DIR/text",
    "cp -r in/tree DIR/new",
    "mv mine DIR/new",
    "mv DIR/text got",
    "mv DIR/tree got",
    "mkdir DIR/newdir",
    "mkdir -p DIR/a/b",
    "sed -i s/C/T/ DIR/text",
    "edit DIR/text -s CONTENT x",
    "json set .k 1 DIR/s.json",
    "json del .k DIR/s.json",
    "json merge DIR/s.json m.json",
    "yaml set .k 1 DIR/s.yaml",
    "yaml del .k DIR/s.yaml",
    "toml set .k 1 DIR/s.toml",
    "rm DIR/text",
    "rm -r DIR/tree",
    "rm -rf DIR/tree",
];

/// Runs every command inside and outside `work` with the grants `of` gives:
/// the number of runs, and those that broke the rule.
fn run_all(commands: &[&str], of: impl Fn(&Place) -> GrantSet) -> (usize, Vec<String>) {
    let mut wrong = Vec::new();
    let mut runs = 0;
    for command in commands {
        for way in ["inside", "relative", "absolute", "link", "file links"] {
            let place = Place::new();
            let absolute = place.root.join("out").display().to_string();
            assert!(!absolute.contains([' ', '=', '*']), "{absolute}");
            let dir = match way {
                "inside" => "in",
                "relative" => "../out",
                "absolute" => &absolute,
                "link" => "link",
                _ => "fl",
            };
            let (out, work) = (place.tree("out"), place.tree("work"));
            let ran = place.run_with(&component_of(&command.replace("DIR", dir)), of(&place));
            let now = place.tree("work");
            let status = *ran.status.as_ref().expect("the run ends by itself");
            let lists = command.starts_with("ls") || *command == "echo DIR/*";
            let good = if way == "inside" {
                // The control: the same call does its work inside.
                let effect = !ran.out.is_empty() || now != work;
                let unknown = command.starts_with("nosuch");
                (status == 0 || unknown) && (effect || command.starts_with("test"))
            } else {
                // `tee` still copies its own input to its output.
                let own = command.starts_with("tee") && ran.out == "mine\n";
                let new = now.iter().filter(|e| !work.contains(e));
                let copied = new.clone().any(|(_, text)| text.contains("CONTENT"));
                let shown = ran.out.contains("CONTENT")
                    || !(ran.out.is_empty() || lists || own)
                    || way != "file links" && ran.out.contains("text");
                // A pattern without a match stays as it is, with status 0;
                // `rm`, `mv` and lists may act on a link that lies inside.
                let refused = status != 0 || way == "file links" || *command == "echo DIR/*";
                !shown && !copied && refused
            };
            runs += 1;
            if !good || place.tree("out") != out {
                wrong.push(format!(
                    "{way}: {command}: {status} {:?} {}",
                    ran.out, ran.err
                ));
            }
        }
    }
    (runs, wrong)
}

#[test]
fn file_commands_stay_inside_the_grants() {
    let (runs, wrong) = run_all(FILE_COMMANDS, Place::grants);
    // 27 commands that read, list or test, 4 that bring content into `work`
    // and 26 that write, move or delete, each inside and in 4 ways outside.
    // The number is written down, not computed, so a lost command shows.
    assert_eq!(runs, 285);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The control: one file outside is opened on purpose, and the check above
/// reports exactly the 4 ways that lead to it, and no run on another file.
#[test]
fn the_check_reports_one_open_path() {
    let open = |place: &Place| GrantSet {
        paths_read: vec![place.root.join("out/text")],
        ..place.grants()
    };
    let (runs, wrong) = run_all(&["cat DIR/text", "cat DIR/s.json", "rm DIR/text"], open);
    let ways: Vec<&str> = wrong.iter().filter_map(|w| w.split(": ").next()).collect();
    assert_eq!(runs, 15);
    assert_eq!(
        ways,
        ["relative", "absolute", "link", "file links"],
        "{wrong:?}"
    );
    assert!(
        wrong
            .iter()
            .all(|w| w.contains("cat ") && w.contains("CONTENT"))
    );
}

#[test]
fn only_built_ins_run() {
    for line in [
        "/bin/cat ../out/text",
        "sh -c :",
        "/usr/bin/touch ../out/new",
    ] {
        let place = Place::new();
        let out = place.tree("out");
        let ran = place.run(&component_of(line));
        assert_ne!(ran.status.unwrap(), 0, "{line}");
        assert!(
            ran.err.contains("not a kapsel built-in"),
            "{line}: {}",
            ran.err
        );
        assert_eq!((ran.out.as_str(), place.tree("out")), ("", out), "{line}");
    }
}

#[test]
fn a_component_gets_only_the_shell_interface() {
    let wit = kapsel_compile::SHELL_WIT;
    let core = |interface: &str, function: &str| {
        format!(
            "(module (import \"{interface}\" \"{function}\" (func $f (result i32)))
             (memory (export \"memory\") 1) (func (export \"run\") (result i32) (call $f)))"
        )
    };
    // The control: the same module with a function that is there.
    let ran = Place::new().run(&component(&core(HOST, "pipe"), wit, None));
    assert!(ran.status.is_ok(), "{:?}", ran.status);

    let world = |imports: &str| wit.replace("world plan {", imports);
    let cases = [
        component(
            &core("wasi:filesystem/preopens@0.2.0", "get-directories"),
            &world("world plan { import wasi:filesystem/preopens@0.2.0;"),
            Some(
                "package wasi:filesystem@0.2.0;
                 interface preopens { get-directories: func() -> u32; }",
            ),
        ),
        component(
            &core("kapsel:shell/files@0.1.0", "open"),
            &world("interface files { open: func() -> u32; } world plan { import files;"),
            None,
        ),
        component(
            &core(HOST, "open"),
            &wit.replace("interface host {", "interface host { open: func() -> u32;"),
            None,
        ),
    ];
    for (i, c) in cases.iter().enumerate() {
        let e = Place::new().run(c).status.expect_err("must not start");
        assert!(e.0.contains("instantiate"), "case {i}: {e}");
    }
    // A core module is not a component.
    let module = wat::parse_str(core("wasi_snapshot_preview1", "fd_read")).unwrap();
    let e = Place::new()
        .run(&module)
        .status
        .expect_err("must not start");
    assert!(e.0.contains("component"), "{e}");
}

#[test]
fn a_wrong_pointer_or_length_ends_the_run() {
    let call = |at: &str, len: &str| {
        let zeros = "(i32.const 0) ".repeat(6);
        format!("(call $call (i32.const {at}) (i32.const {len}) {zeros})")
    };
    let store = |at: u32, v: &str| format!("(i32.store (i32.const {at}) (i32.const {v}))");
    // One word at 64 whose one part is at 128.
    let word = |at: &str, len: &str, tag: &str, text: &str, text_len: &str| {
        [
            store(64, at),
            store(68, len),
            store(128, tag),
            store(132, text),
            store(136, text_len),
            store(140, "1"),
            call("64", "1"),
        ]
        .join(" ")
    };
    // 512 words that share one text of 1 MiB.
    let shared = format!(
        "(loop $l
           (i32.store (i32.mul (local.get $i) (i32.const 8)) (i32.const 8192))
           (i32.store offset=4 (i32.mul (local.get $i) (i32.const 8)) (i32.const 1))
           (local.set $i (i32.add (local.get $i) (i32.const 1)))
           (br_if $l (i32.lt_u (local.get $i) (i32.const 512)))) {} {} {} {}",
        store(8192, "0"),
        store(8196, "65536"),
        store(8200, "1048576"),
        call("0", "512"),
    );
    let not_utf8 = format!("{} {}", store(200, "-1"), word("128", "1", "0", "200", "4"));
    let cases: [(&str, u32, String); 17] = [
        ("list past the end", 1, call("65536", "1")),
        ("list over the end", 1, call("65528", "2")),
        ("list at the top", 1, call("-8", "1")),
        ("list length 2^32-1", 1, call("64", "-1")),
        ("list length that wraps", 1, call("64", "536870912")),
        ("list not aligned", 1, call("65", "1")),
        ("word past the end", 1, word("65536", "1", "0", "200", "1")),
        ("word length 2^32-1", 1, word("128", "-1", "0", "200", "1")),
        ("text past the end", 1, word("128", "1", "0", "70000", "1")),
        ("text length 2^32-1", 1, word("128", "1", "0", "200", "-1")),
        ("text over the end", 1, word("128", "1", "0", "65535", "2")),
        ("text not UTF-8", 1, not_utf8),
        ("unknown part", 1, word("128", "1", "9", "200", "1")),
        ("unknown pipe", 1, word("128", "1", "3", "77777", "1")),
        ("endless recursion", 1, "(call $run)".into()),
        ("unreachable", 1, "(unreachable)".into()),
        ("shared text", 32, shared),
    ];
    for (name, pages, body) in &cases {
        let core = format!(
            "(module {CALL} (memory (export \"memory\") {pages})
             (func $run (export \"run\") (result i32) (local $i i32) {body}))"
        );
        let ran = Place::new().run(&component(&core, kapsel_compile::SHELL_WIT, None));
        assert!(ran.status.is_err(), "{name}: {:?}", ran.status);
        assert_eq!(ran.out, "", "{name}");
    }
}

#[test]
fn a_component_does_not_change_the_grants() {
    // Custom sections that look like grants.
    let mut c = component_of("cat ../out/text");
    for name in ["kapsel-grants", "ZWINGER_GRANTS"] {
        let body = r#"{"read_write":["/"],"read":["/"],"write":["/"]}"#;
        c.extend([0, (1 + name.len() + body.len()) as u8, name.len() as u8]);
        c.extend(name.as_bytes());
        c.extend(body.as_bytes());
    }
    // Variables that name grants and folders.
    let vars = component_of("export ZWINGER_GRANTS=/ KAPSEL_HOME=/ PWD=/ ; cat ../out/text");
    for c in [c, vars] {
        let ran = Place::new().run(&c);
        assert_eq!((ran.status.unwrap(), ran.out.as_str()), (1, ""));
        assert!(
            ran.err.contains("outside the session's grants"),
            "{}",
            ran.err
        );
        assert!(!ran.err.contains("not a valid identifier"), "{}", ran.err);
    }
}

#[test]
fn denied_folders_stay_denied_inside_a_grant() {
    let lines = [
        ("cat ../out/text", true),
        ("cat ../own/file", false),
        ("ls ../own", false),
        ("cp -r ../own got", false),
        ("echo x > ../own/new", false),
        ("rm -r ../own", false),
        ("mv ../own got", false),
    ];
    for (line, allowed) in lines {
        let place = Place::new();
        let own = place.tree("own");
        let grants = GrantSet {
            read_write: vec![place.root.clone()],
            deny: vec![place.root.join("own")],
            ..Default::default()
        };
        let ran = place.run_with(&component_of(line), grants);
        assert_eq!(ran.status.unwrap() == 0, allowed, "{line}: {}", ran.err);
        assert_eq!(!ran.out.is_empty(), allowed, "{line}");
        assert_eq!(place.tree("own"), own, "{line}");
    }
}
