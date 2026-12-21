//! Mixed nursery churn leaves a few object, closure and array graphs alive.
//! Keep the holder across rounds so replacement also exercises the barrier.

#[test]
fn young_sweep_preserves_old_holders_and_new_snapshots() {
    let result = zipp_vm::run(
        r#"
        "use strict";
        function packet(i) {
            const key = "item/" + i;
            const obj = {value:i, key:key};
            const row = [obj, key, i];
            return {row, read: () => obj, key};
        }
        const saved = {first: packet(0), recent: null};
        const snapshots = [];
        for (let round = 1; round <= 6; round++) {
            for (let i = 0; i < 4800; i++) {
                const n = 4800 * round + i;
                const p = packet(n);
                if (i === 1) snapshots.push(p);
                if (i === 2) saved.recent = p;
                if (p.read() !== p.row[0] || p.row[2] !== n) throw n;
            }
            if (saved.recent.read().value !== 4800 * round + 2) throw round;
        }
        let total = 0;
        for (let i = 0; i < snapshots.length; i++) {
            const p = snapshots[i];
            const n = (i + 1) * 4800 + 1;
            if (p.read() !== p.row[0] || p.key !== "item/" + n || p.row[1] !== p.key) throw n;
            total += p.read().value;
        }
        console.log(saved.first.read().key, saved.recent.key, total);
        "#,
    )
    .unwrap();
    assert_eq!(result.error, None, "{:?}", result.errput);
    assert_eq!(result.output, ["item/0 item/28802 100806"]);
}
