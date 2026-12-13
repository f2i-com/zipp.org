use zipp_vm::run;

#[test]
fn successive_reactions_recheck_callback_operands_and_fifo_order() {
    let r = run(
        r#"
        const add = x => x + 1;
        const twice = x => x * 2;
        const capture = n => x => x + n;
        const log = [];
        function enqueue(x, fn) {
            Promise.resolve(x).then(fn).then(y => log.push(y));
        }
        for (let i = 0; i < 20; i++) enqueue(i, add);
        enqueue(4, twice);
        enqueue(5, twice);
        enqueue(6, capture(20));
        enqueue(7, capture(40));
        enqueue("8", add);
        enqueue(9, add);
        Promise.resolve().then(() => Promise.resolve().then(() => console.log(log.join(","))));
        "#,
    )
    .unwrap();
    assert!(r.error.is_none(), "{:?}", r.errput);
    assert_eq!(r.output, ["1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,8,10,26,47,81,10"]);
}
