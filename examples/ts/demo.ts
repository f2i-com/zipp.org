// ZIPP Modular Plugin Demo: Full TypeScript running directly on core ZIPP VM + x86-64 JIT!
interface Point {
  readonly x: number;
  readonly y: number;
}

enum Color {
  Red = 1,
  Green = 2,
  Blue = 4,
}

const enum Flags {
  Fast = 10,
  Light = 20,
}

namespace MathUtil {
  export function distSq(a: Point, b: Point): number {
    const dx = a.x - b.x;
    const dy = a.y - b.y;
    return dx * dx + dy * dy;
  }
}

class Box<T> {
  constructor(public readonly label: string, private value: T) {}
  get(): T {
    return this.value;
  }
}

const p1: Point = { x: 1, y: 2 };
const p2: Point = { x: 4, y: 6 };
const b = new Box<number>("score", Flags.Fast + Flags.Light);
console.log("TS plugin:", b.label, b.get(), Color[Color.Green], MathUtil.distSq(p1, p2));

// Hot loop to verify JIT speed on TS code!
function sum(n: number): number {
  let acc: number = 0;
  for (let i: number = 0; i < n; i++) {
    acc = (acc + i) | 0;
  }
  return acc;
}
console.log("sum(1_000_000) =", sum(1_000_000));
