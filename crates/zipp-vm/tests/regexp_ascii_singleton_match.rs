//! A character class with one ASCII member may also match non-ASCII text.

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected error {:?}", out.error);
    out.output
}

#[test]
fn global_class_counts_hits_and_preserves_match_state() {
    let out = run_ok(r#"
        function scan(s, re) { return s.match(re); }
        const re = /[,、，،]/g;
        let total = 0;
        for (let i = 0; i < 1000; i++) total += scan("a,b,,c", re).length;
        console.log(total);

        /(prior)/.test("prior");
        re.lastIndex = 99;
        const hits = scan("a,".repeat(70) + "z", re);
        hits[0] += "x";
        console.log([hits.length, hits[0], hits[1], hits[69], re.lastIndex,
                     RegExp.leftContext.length, RegExp.lastMatch, RegExp.rightContext,
                     RegExp.$1].join("|"));
        re.lastIndex = 3;
        console.log([scan("none", re) === null, re.lastIndex,
                     RegExp.leftContext.length, RegExp.rightContext].join("|"));
        console.log(scan(",、，،", re).join(""));
    "#);
    assert_eq!(out, ["3000", "70|,x|,|,|0|139|,|z|", "true|0|139|z", ",、，،"]);
}

#[test]
fn singleton_requires_ascii_input_one_byte_and_nonsticky_global_search() {
    let out = run_ok(r#"
        const re = /[zé]/gu;
        console.log("zza".match(re).join(""));
        console.log("😀zé!".match(re).join(""), RegExp.leftContext.length);
        console.log("\uD800zé".match(re).join(""), RegExp.leftContext.length);
        console.log("aA".match(/[aé]/gi).join(""));
        console.log("aaba".match(/[aé]+/g).join("|"));
        console.log("aaba".match(/[aé]/gy).length);
        console.log("ba".match(/[aé]/).index);
        re.exec = () => null;
        console.log("zz".match(re) === null);
    "#);
    assert_eq!(out, ["zz", "zé 3", "zé 2", "aA", "aa|a", "2", "1", "true"]);
}

#[test]
fn count_only_singleton_preserves_misses_and_final_match() {
    let out = run_ok(r#"
        const re = /[,、，،]/g;
        function count(s) { return (s.match(re) ?? []).length; }
        function direct(s) { return s.match(re).length; }
        const many = "x,".repeat(65) + "z";
        for (let i = 0; i < 500; i++) {
            if (count("none") !== 0 || count(many) !== 65 || direct("a,b,c") !== 2)
                throw Error("count");
        }
        /(prior)/.test("prior");
        re.lastIndex = 7;
        console.log([count(many), re.lastIndex, RegExp.leftContext.length,
                     RegExp.lastMatch, RegExp.rightContext, RegExp.$1].join("|"));
        re.lastIndex = 4;
        console.log(count("none"), re.lastIndex, RegExp.rightContext);
        re.lastIndex = 2;
        try { direct("none"); }
        catch (e) { console.log(e.name, re.lastIndex, RegExp.rightContext); }
        console.log(count("😀,、，،"), RegExp.leftContext.length, RegExp.lastMatch);
    "#);
    assert_eq!(out, ["65|0|129|,|z|", "0 0 z", "TypeError 0 z", "4 5 ،"]);
}
