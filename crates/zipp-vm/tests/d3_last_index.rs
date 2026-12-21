//! A compiled callback can call through several methods before the array probe.

#[test]
fn captured_last_index_observes_the_start_and_falls_back_before_effects() {
    let out = zipp_vm::run(
        r#"
        const one = {}, two = {};
        class Stack {
            constructor() {
                this.items = [one, two, one, two];
                this.top = 2;
            }
            locate(entry) {
                return this.items.lastIndexOf(entry, this.top);
            }
            contains(entry) {
                return this.locate(entry) !== -1;
            }
            first(entries) {
                return entries.findIndex(entry => this.contains(entry));
            }
        }
        const stack = new Stack();
        const entries = [one, two];
        let sum = 0;
        for (let i = 0; i < 4096; i++)
            sum += stack.first(entries) + stack.locate(one);
        console.log(sum, stack.locate(two), stack.locate({}));
        stack.top = -2;
        console.log(stack.locate(one));
        stack.top = 20;
        console.log(stack.locate(two));
        stack.top = 1;
        stack.items = [1, NaN, 2];
        console.log(stack.locate(NaN), stack.locate(1));
        stack.items = ['ab', ['a','b'].join('')];
        console.log(stack.locate('ab'));
        stack.items = [one, , one];
        console.log(stack.locate(undefined), stack.locate(one));
        const proto = Object.create(Array.prototype);
        proto[1] = two;
        Object.setPrototypeOf(stack.items, proto);
        console.log(stack.locate(two));
        stack.items = [one, one];
        let reads = 0;
        Object.defineProperty(stack.items, 1, { get() { reads++; return two; } });
        console.log(stack.locate(one), stack.locate(two), reads);
        stack.items = [one, two];
        let conversions = 0;
        stack.top = { valueOf() { conversions++; return 1; } };
        console.log(stack.locate(two), conversions);
        stack.top = { valueOf() { throw 'coerce'; } };
        try { stack.locate(one); } catch (error) { console.log(error); }
        let calls = 0;
        stack.items.lastIndexOf = function() { calls++; return 51; };
        stack.top = 1;
        console.log(stack.locate(two), calls);
        delete stack.items.lastIndexOf;
        let starts = 0;
        Object.defineProperty(stack, 'top', {get() {
            starts++;
            stack.items.lastIndexOf = () => 99;
            return 1;
        }});
        console.log(stack.locate(two), stack.locate(two), starts);
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(
        out.output,
        [
            "8192 1 -1",
            "2",
            "3",
            "-1 0",
            "1",
            "-1 0",
            "1",
            "0 1 2",
            "1 1",
            "coerce",
            "51 1",
            "1 99 2",
        ]
    );
}
