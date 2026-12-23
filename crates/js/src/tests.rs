use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::Engine;

fn run(source: &str) -> String {
    let mut engine = Engine::new();
    let value = engine.eval(source).expect("script failed");
    engine
        .vm_mut()
        .to_string(&value)
        .expect("to_string failed")
}

fn logs(source: &str) -> Vec<String> {
    let mut engine = Engine::new();
    engine.eval(source).expect("script failed");
    engine.take_output()
}

fn error_message(source: &str) -> String {
    let mut engine = Engine::new();
    match engine.eval(source) {
        Ok(value) => panic!("expected an error, got {value:?}"),
        Err(error) => error.message(),
    }
}

#[test]
fn arithmetic_and_precedence() {
    assert_eq!(run("1 + 2 * 3"), "7");
    assert_eq!(run("(1 + 2) * 3"), "9");
    assert_eq!(run("2 ** 3 ** 2"), "512");
    assert_eq!(run("7 % 3"), "1");
    assert_eq!(run("-7 % 3"), "-1");
    assert_eq!(run("10 / 4"), "2.5");
    assert_eq!(run("1 / 3"), "0.3333333333333333");
    assert_eq!(run("1e21"), "1e+21");
    assert_eq!(run("0.0000001"), "1e-7");
    assert_eq!(run("0.000001"), "0.000001");
    assert_eq!(run("1 << 4"), "16");
    assert_eq!(run("-1 >>> 0"), "4294967295");
    assert_eq!(run("~5"), "-6");
    assert_eq!(run("0.1 + 0.2"), "0.30000000000000004");
}

#[test]
fn coercion_and_equality() {
    assert_eq!(run("'a' + 1"), "a1");
    assert_eq!(run("1 + '2'"), "12");
    assert_eq!(run("1 + 2 + '3'"), "33");
    assert_eq!(run("'3' - 1"), "2");
    assert_eq!(run("null + 1"), "1");
    assert_eq!(run("undefined + 1"), "NaN");
    assert_eq!(run("1 == '1'"), "true");
    assert_eq!(run("1 === '1'"), "false");
    assert_eq!(run("null == undefined"), "true");
    assert_eq!(run("null === undefined"), "false");
    assert_eq!(run("NaN == NaN"), "false");
    assert_eq!(run("[1] == 1"), "true");
    assert_eq!(run("typeof null"), "object");
    assert_eq!(run("typeof function(){}"), "function");
    assert_eq!(run("typeof undeclared_name"), "undefined");
    assert_eq!(run("0 == false"), "true");
    assert_eq!(run("'' == 0"), "true");
}

#[test]
fn variables_hoisting_and_closures() {
    assert_eq!(
        run("var x = 1; function f() { var x = 2; return x; } f() + x"),
        "3"
    );
    assert_eq!(
        run("function f() { return x; var x = 5; } f()"),
        "undefined"
    );
    assert_eq!(
        run("var f = []; for (let i = 0; i < 3; i++) { f.push(() => i); } f.map(x => x()).join(',')"),
        "0,1,2"
    );
    assert_eq!(
        run("function make(n) { let count = n; return function() { count += 1; return count; }; } let c = make(10); c(); c()"),
        "12"
    );
    assert_eq!(run("let x = 1; { let x = 2; } x"), "1");
    assert_eq!(run("const x = 3; x"), "3");
    assert_eq!(run("var x = 1; x = 2; x"), "2");
}

#[test]
fn control_flow() {
    assert_eq!(run("let s = 0; for (let i = 0; i < 5; i++) s += i; s"), "10");
    assert_eq!(run("let i = 0; while (i < 3) i++; i"), "3");
    assert_eq!(run("let i = 0; do { i++; } while (i < 4); i"), "4");
    assert_eq!(
        run("let s = ''; outer: for (let i = 0; i < 3; i++) { for (let j = 0; j < 3; j++) { if (j === 1) continue; if (i === 2) break outer; s += i + '' + j; } } s"),
        "00021012"
    );
    assert_eq!(
        run("let x = 2, r = ''; switch (x) { case 1: r = 'a'; break; case 2: r = 'b'; case 3: r += 'c'; break; default: r = 'd'; } r"),
        "bc"
    );
    assert_eq!(
        run("let out = []; for (const k in {a: 1, b: 2}) out.push(k); out.join(',')"),
        "a,b"
    );
    assert_eq!(
        run("let out = []; for (const v of [1, 2, 3]) out.push(v * 2); out.join(',')"),
        "2,4,6"
    );
    assert_eq!(run("let r = 'a'; if (0) r = 'x'; else r = 'b'; r"), "b");
    assert_eq!(run("true ? 1 : 2"), "1");
    assert_eq!(run("1 && 2"), "2");
    assert_eq!(run("0 || 'x'"), "x");
    assert_eq!(run("null ?? 'd'"), "d");
    assert_eq!(run("0 ?? 'd'"), "0");
}

#[test]
fn functions_and_this() {
    assert_eq!(
        run("function fact(n) { return n <= 1 ? 1 : n * fact(n - 1); } fact(6)"),
        "720"
    );
    assert_eq!(
        run("function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); } fib(12)"),
        "144"
    );
    assert_eq!(run("const add = (a, b) => a + b; add(2, 3)"), "5");
    assert_eq!(run("const sq = x => x * x; sq(7)"), "49");
    assert_eq!(
        run("function f(a, b = 2, ...rest) { return a + b + rest.reduce((x, y) => x + y, 0); } f(1)"),
        "3"
    );
    assert_eq!(
        run("function f(a, b = 2, ...rest) { return a + b + rest.reduce((x, y) => x + y, 0); } f(1, 3, 4, 5)"),
        "13"
    );
    assert_eq!(
        run("function f() { return arguments.length + arguments[0]; } f(4, 5)"),
        "6"
    );
    assert_eq!(
        run("const obj = { v: 42, get() { return this.v; } }; obj.get()"),
        "42"
    );
    assert_eq!(
        run("const obj = { v: 42, get() { const f = () => this.v; return f(); } }; obj.get()"),
        "42"
    );
    assert_eq!(
        run("function f(a, b) { return this.x + a + b; } f.call({x: 1}, 2, 3)"),
        "6"
    );
    assert_eq!(
        run("function f(a, b) { return this.x + a + b; } f.apply({x: 1}, [2, 3])"),
        "6"
    );
    assert_eq!(
        run("function f(a) { return this.x + a; } const g = f.bind({x: 10}, 5); g()"),
        "15"
    );
    assert_eq!(run("(function() { return 7; })()"), "7");
    assert_eq!(
        run("let x = 1; function f() { let x = 2; return () => () => x; } f()()()"),
        "2"
    );
}

#[test]
fn objects_and_prototypes() {
    assert_eq!(run("const o = {a: 1, b: 2}; o.a + o.b"), "3");
    assert_eq!(run("const k = 'x'; const o = {[k]: 5}; o.x"), "5");
    assert_eq!(run("const o = {a: 1}; o.b = 2; delete o.a; Object.keys(o).join(',')"), "b");
    assert_eq!(run("'a' in {a: 1}"), "true");
    assert_eq!(run("const o = { get x() { return 9; } }; o.x"), "9");
    assert_eq!(
        run("let v = 0; const o = { get x() { return v; }, set x(n) { v = n * 2; } }; o.x = 4; o.x"),
        "8"
    );
    assert_eq!(
        run("const p = { greet() { return 'hi ' + this.name; } }; const o = Object.create(p); o.name = 'bob'; o.greet()"),
        "hi bob"
    );
    assert_eq!(
        run("function A() {} A.prototype.f = function() { return 1; }; const a = new A(); a.f()"),
        "1"
    );
    assert_eq!(run("function A() {} const a = new A(); a instanceof A"), "true");
    assert_eq!(
        run("function A() {} const a = new A(); [a instanceof A, a instanceof Object, Array.isArray(a)]"),
        "true,true,false"
    );
    assert_eq!(
        run("Object.entries({a: 1, b: 2}).map(([k, v]) => k + v).join(',')"),
        "a1,b2"
    );
    assert_eq!(run("Object.assign({}, {a: 1}, {b: 2}).b"), "2");
    assert_eq!(run("const o = {a: 1}; Object.defineProperty(o, 'b', {value: 2, enumerable: false}); Object.keys(o).join(',')"), "a");
    assert_eq!(run("const o = {a: 1}; Object.hasOwn(o, 'a')"), "true");
    assert_eq!(run("Object.is(NaN, NaN)"), "true");
    assert_eq!(run("Object.is(0, -0)"), "false");
    assert_eq!(run("const o = {a: 1, b: 2}; const {a, ...rest} = o; a + rest.b"), "3");
    assert_eq!(run("const [a, , c = 9] = [1, 2]; a + c"), "10");
    assert_eq!(run("const {x: y} = {x: 5}; y"), "5");
    assert_eq!(run("({a: 1, ...{b: 2}}).b"), "2");
    assert_eq!(run("const o = {}; o?.a?.b"), "undefined");
    assert_eq!(run("const o = {a: {b: 3}}; o?.a?.b"), "3");
    assert_eq!(run("const f = null; f?.()"), "undefined");
}

#[test]
fn arrays() {
    assert_eq!(run("[1, 2, 3].length"), "3");
    assert_eq!(run("[1, 2, 3].map(x => x * 2).join(',')"), "2,4,6");
    assert_eq!(run("[1, 2, 3, 4].filter(x => x % 2 === 0).join(',')"), "2,4");
    assert_eq!(run("[1, 2, 3].reduce((a, b) => a + b)"), "6");
    assert_eq!(run("[1, 2, 3].reduce((a, b) => a + b, 10)"), "16");
    assert_eq!(run("[1, 2, 3].reduceRight((a, b) => a + b, '')"), "321");
    assert_eq!(run("[1, 2, 3].some(x => x > 2)"), "true");
    assert_eq!(run("[1, 2, 3].every(x => x > 0)"), "true");
    assert_eq!(run("[1, 2, 3].find(x => x > 1)"), "2");
    assert_eq!(run("[1, 2, 3].findIndex(x => x > 1)"), "1");
    assert_eq!(run("[1, 2, 3].includes(2)"), "true");
    assert_eq!(run("[1, 2, 3].indexOf(3)"), "2");
    assert_eq!(run("[1, 2, 3].lastIndexOf(1)"), "0");
    assert_eq!(run("const a = [1, 2, 3]; a.push(4); a.pop(); a.shift(); a.unshift(0); a.join(',')"), "0,2,3");
    assert_eq!(run("[1, 2, 3].slice(1).join(',')"), "2,3");
    assert_eq!(run("[1, 2, 3, 4].slice(-2).join(',')"), "3,4");
    assert_eq!(run("const a = [1, 2, 3, 4]; const r = a.splice(1, 2, 9); r.join(',') + '|' + a.join(',')"), "2,3|1,9,4");
    assert_eq!(run("[3, 1, 2].sort().join(',')"), "1,2,3");
    assert_eq!(run("[10, 9, 1].sort((a, b) => a - b).join(',')"), "1,9,10");
    assert_eq!(run("[1, 2, 3].reverse().join(',')"), "3,2,1");
    assert_eq!(run("[1, [2, [3]]].flat(2).join(',')"), "1,2,3");
    assert_eq!(run("[1, 2].flatMap(x => [x, x * 10]).join(',')"), "1,10,2,20");
    assert_eq!(run("Array.from('abc').join('-')"), "a-b-c");
    assert_eq!(run("Array.from({length: 3}, (_, i) => i).join(',')"), "0,1,2");
    assert_eq!(run("Array.of(1, 2).concat([3]).join(',')"), "1,2,3");
    assert_eq!(run("Array.isArray([])"), "true");
    assert_eq!(run("[1, 2, 3].at(-1)"), "3");
    assert_eq!(run("[1, 2, 3].fill(0, 1).join(',')"), "1,0,0");
    assert_eq!(run("[...[1, 2], 3].join(',')"), "1,2,3");
    assert_eq!(run("const [a, b, ...rest] = [1, 2, 3, 4]; rest.join(',')"), "3,4");
    assert_eq!(run("let a = [1, 2, 3]; a.length = 1; a.join(',')"), "1");
    assert_eq!(run("[1, 2, 3].forEach(x => console.log(x)); 0"), "0");
    assert_eq!(
        logs("[1, 2, 3].forEach((x, i) => console.log(i, x))"),
        vec!["0 1".to_string(), "1 2".to_string(), "2 3".to_string()]
    );
    assert_eq!(run("Math.max(...[1, 5, 3])"), "5");
}

#[test]
fn strings_and_templates() {
    assert_eq!(run("'abc'.length"), "3");
    assert_eq!(run("'abc'[1]"), "b");
    assert_eq!(run("'abc'.charAt(2)"), "c");
    assert_eq!(run("'abc'.charCodeAt(0)"), "97");
    assert_eq!(run("String.fromCharCode(65, 66)"), "AB");
    assert_eq!(run("'hello world'.indexOf('o')"), "4");
    assert_eq!(run("'hello world'.lastIndexOf('o')"), "7");
    assert_eq!(run("'hello'.includes('ell')"), "true");
    assert_eq!(run("'hello'.startsWith('he')"), "true");
    assert_eq!(run("'hello'.endsWith('lo')"), "true");
    assert_eq!(run("'hello'.slice(1, 4)"), "ell");
    assert_eq!(run("'hello'.slice(-3)"), "llo");
    assert_eq!(run("'hello'.substring(4, 1)"), "ell");
    assert_eq!(run("'hello'.substr(1, 3)"), "ell");
    assert_eq!(run("'Hi'.toUpperCase() + 'X'.toLowerCase()"), "HIx");
    assert_eq!(run("'  hi  '.trim()"), "hi");
    assert_eq!(run("'ab'.repeat(3)"), "ababab");
    assert_eq!(run("'5'.padStart(3, '0')"), "005");
    assert_eq!(run("'5'.padEnd(3, 'x')"), "5xx");
    assert_eq!(run("'a-b-c'.split('-').join('|')"), "a|b|c");
    assert_eq!(run("'abc'.split('').join(',')"), "a,b,c");
    assert_eq!(run("'hello world'.replace('world', 'js')"), "hello js");
    assert_eq!(run("'aaa'.replaceAll('a', 'b')"), "bbb");
    assert_eq!(run("'a1b2'.replace(/(\\d)/g, '[$1]')"), "a[1]b[2]");
    assert_eq!(run("'abc'.replace(/b/, m => m.toUpperCase())"), "aBc");
    assert_eq!(run("`a${1 + 2}b`"), "a3b");
    assert_eq!(run("const name = 'x'; `hello ${name}!`"), "hello x!");
    assert_eq!(run("`${`nested ${2}`}`"), "nested 2");
    assert_eq!(run("'a,b,c'.split(',').length"), "3");
    assert_eq!(run("'a,b,c'.split(',', 2).join('-')"), "a-b");
    assert_eq!(run("'hello'.concat(' ', 'world')"), "hello world");
    assert_eq!(run("'abc'.at(-1)"), "c");
    assert_eq!(run("String(123) + String(true)"), "123true");
    assert_eq!(run("String.fromCodePoint(0x1f600).length > 0"), "true");
}

#[test]
fn numbers_math_and_parsing() {
    assert_eq!(run("parseInt('42px')"), "42");
    assert_eq!(run("parseInt('0x1f')"), "31");
    assert_eq!(run("parseInt('101', 2)"), "5");
    assert_eq!(run("parseFloat('3.5abc')"), "3.5");
    assert_eq!(run("isNaN('abc')"), "true");
    assert_eq!(run("Number.isNaN('abc')"), "false");
    assert_eq!(run("Number.isInteger(4.0)"), "true");
    assert_eq!(run("Number.isInteger(4.5)"), "false");
    assert_eq!(run("Number.isSafeInteger(9007199254740991)"), "true");
    assert_eq!(run("(255).toString(16)"), "ff");
    assert_eq!(run("(3.14159).toFixed(2)"), "3.14");
    assert_eq!(run("Number(' 12 ')"), "12");
    assert_eq!(run("Number('')"), "0");
    assert_eq!(run("Number('x')"), "NaN");
    assert_eq!(run("Math.abs(-3)"), "3");
    assert_eq!(run("Math.floor(2.9)"), "2");
    assert_eq!(run("Math.ceil(2.1)"), "3");
    assert_eq!(run("Math.round(2.5)"), "3");
    assert_eq!(run("Math.round(-2.5)"), "-2");
    assert_eq!(run("Math.trunc(-2.9)"), "-2");
    assert_eq!(run("Math.sqrt(16)"), "4");
    assert_eq!(run("Math.pow(2, 10)"), "1024");
    assert_eq!(run("Math.min(3, 1, 2)"), "1");
    assert_eq!(run("Math.max(3, 1, 2)"), "3");
    assert_eq!(run("Math.sign(-4)"), "-1");
    assert_eq!(run("Math.imul(2, 3)"), "6");
    assert_eq!(run("Math.clz32(1)"), "31");
    assert_eq!(run("Math.log2(8)"), "3");
    assert_eq!(run("Math.log10(1000)"), "3");
    assert_eq!(run("Math.sin(0)"), "0");
    assert_eq!(run("Math.cos(0)"), "1");
    assert_eq!(run("Math.exp(0)"), "1");
    assert_eq!(run("Math.log(Math.E)"), "1");
    assert_eq!(run("Math.atan2(1, 1) / Math.PI"), "0.25");
    assert_eq!(run("Math.cbrt(27)"), "3");
    assert_eq!(run("Math.PI > 3.14 && Math.PI < 3.15"), "true");
    assert_eq!(run("Math.random() >= 0 && Math.random() < 1"), "true");
    assert_eq!(run("0/0"), "NaN");
    assert_eq!(run("1/0"), "Infinity");
    assert_eq!(run("-1/0"), "-Infinity");
}

#[test]
fn json_and_errors() {
    assert_eq!(run("JSON.stringify({a: 1, b: [true, null, 'x']})"), "{\"a\":1,\"b\":[true,null,\"x\"]}");
    assert_eq!(run("JSON.stringify({a: 1}, null, 2)"), "{\n  \"a\": 1\n}");
    assert_eq!(run("JSON.stringify([undefined, function(){}])"), "[null,null]");
    assert_eq!(run("JSON.stringify({a: undefined, b: 1})"), "{\"b\":1}");
    assert_eq!(run("JSON.stringify('a\"b\\nc')"), "\"a\\\"b\\nc\"");
    assert_eq!(run("JSON.stringify(NaN)"), "null");
    assert_eq!(run("JSON.parse('{\"a\":[1,2],\"b\":\"x\"}').a[1]"), "2");
    assert_eq!(run("JSON.parse('\"a\\\\nb\"')"), "a\nb");
    assert_eq!(run("JSON.parse('1e3')"), "1000");
    assert_eq!(run("JSON.parse('[1,2,3]').map(x => x + 1).join(',')"), "2,3,4");
    assert_eq!(
        run("let ok = false; try { JSON.parse('{bad}'); } catch (e) { ok = e instanceof SyntaxError; } ok"),
        "true"
    );
    assert_eq!(run("let m; try { throw new Error('boom'); } catch (e) { m = e.message; } m"), "boom");
    assert_eq!(run("let x; try { throw 'x'; } catch (e) { x = e; } x"), "x");
    assert_eq!(
        run("let log = []; try { log.push('try'); throw 1; } catch (e) { log.push('catch'); } finally { log.push('finally'); } log.join(',')"),
        "try,catch,finally"
    );
    assert_eq!(
        run("let out = ''; try { try { throw 1; } finally { out += 'f'; } } catch (e) { out += 'c' + e; } out"),
        "fc1"
    );
    assert_eq!(
        run("function f() { try { return 'a'; } finally { console.log('fin'); } } f()"),
        "a"
    );
    assert_eq!(
        run("let n = 0; try { throw 1; } catch (e) { n = 1; } finally { n += 10; } n"),
        "11"
    );
    assert_eq!(
        run("function f() { try { throw 1; } catch (e) { return 'caught'; } finally { return 'finally'; } } f()"),
        "finally"
    );
    assert_eq!(
        error_message("undefinedVariable"),
        "ReferenceError: undefinedVariable 未定义"
    );
    assert_eq!(
        run("let ok = false; try { null.x; } catch (e) { ok = e instanceof TypeError; } ok"),
        "true"
    );
    assert_eq!(
        run("let ok = false; try { [].reduce((a, b) => a); } catch (e) { ok = e instanceof TypeError; } ok"),
        "true"
    );
    assert_eq!(run("new Error('m').toString()"), "Error: m");
    assert_eq!(run("new TypeError('m').name"), "TypeError");
    assert_eq!(run("new RangeError('m') instanceof Error"), "true");
}

#[test]
fn classes() {
    assert_eq!(
        run("class Point { constructor(x, y) { this.x = x; this.y = y; } sum() { return this.x + this.y; } } new Point(2, 3).sum()"),
        "5"
    );
    assert_eq!(
        run("class A { constructor() { this.v = 1; } get() { return this.v; } } class B extends A { constructor() { super(); this.v = 2; } get() { return super.get() * 10; } } new B().get()"),
        "20"
    );
    assert_eq!(
        run("class A { static make() { return new A(); } } A.make() instanceof A"),
        "true"
    );
    assert_eq!(
        run("class A { constructor() { this.v = 1; } } class B extends A {} new B().v"),
        "1"
    );
    assert_eq!(
        run("class C { get value() { return 7; } set value(v) { this._v = v; } } const c = new C(); c.value = 3; [c.value, c._v]"),
        "7,3"
    );
    assert_eq!(
        run("class A {} class B extends A {} new B() instanceof A"),
        "true"
    );
    assert_eq!(
        error_message("class A {} A()"),
        "TypeError: 类构造函数必须使用 new 调用"
    );
    assert_eq!(run("const P = class { constructor() { this.v = 5; } }; new P().v"), "5");
}

#[test]
fn collections_and_builtins() {
    assert_eq!(run("const m = new Map(); m.set('a', 1).set('b', 2); [m.size, m.get('a'), m.has('b')]"), "2,1,true");
    assert_eq!(run("const m = new Map([['a', 1], ['b', 2]]); [...m.keys()].join(',')"), "a,b");
    assert_eq!(run("const m = new Map(); m.set('a', 1); m.delete('a'); m.size"), "0");
    assert_eq!(run("const s = new Set([1, 2, 2, 3]); [...s].join(',')"), "1,2,3");
    assert_eq!(run("const s = new Set(); s.add('a'); s.has('a')"), "true");
    assert_eq!(
        run("const out = []; new Map([[1, 'a']]).forEach((v, k) => out.push(k + v)); out.join(',')"),
        "1a"
    );
    assert_eq!(run("const d = new Date(0); d.toISOString()"), "1970-01-01T00:00:00.000Z");
    assert_eq!(run("const d = new Date(0); [d.getUTCFullYear(), d.getUTCMonth(), d.getUTCDate()]"), "1970,0,1");
    assert_eq!(run("new Date(2024, 0, 15).getDate()"), "15");
    assert_eq!(run("Date.UTC(2000, 0, 1)"), "946684800000");
    assert_eq!(run("new Date(0).getDay()"), "4");
    assert_eq!(run("new Date('x').getTime()"), "NaN");
    assert_eq!(run("/a+b/.test('xxaab')"), "true");
    assert_eq!(run("/a+b/.exec('xxaab')?.[0]"), "aab");
    assert_eq!(run("'abc123'.match(/\\d+/)[0]"), "123");
    assert_eq!(run("'a1b2c3'.match(/\\d/g).join('')"), "123");
    assert_eq!(run("'abc'.search(/b/)"), "1");
    assert_eq!(run("'a1b2'.split(/\\d/).join('-')"), "a-b-");
    assert_eq!(run("new RegExp('^a.*z$').test('abcz')"), "true");
    assert_eq!(run("/abc/i.test('ABC')"), "true");
    assert_eq!(run("'aAbB'.replace(/a/gi, 'x')"), "xxbB");
    assert_eq!(run("const it = [1, 2].values(); const a = it.next(); const b = it.next(); const c = it.next(); [a.value, b.value, c.done]"), "1,2,true");
    assert_eq!(run("[...'abc'].join('-')"), "a-b-c");
    assert_eq!(run("[...new Set([1, 2, 2])].join(',')"), "1,2");
    assert_eq!(run("encodeURIComponent('a b/中')"), "a%20b%2F%E4%B8%AD");
    assert_eq!(run("decodeURIComponent('a%20b')"), "a b");
    assert_eq!(run("const o = {a: 1}; console.log(o); 0"), "0");
}

#[test]
fn console_and_completion_values() {
    assert_eq!(logs("console.log('hello', 42, true)"), vec!["hello 42 true".to_string()]);
    assert_eq!(logs("console.error('bad'); console.warn('warn')"), vec!["bad".to_string(), "warn".to_string()]);
    assert_eq!(logs("console.log([1, 2, 3])"), vec!["[1, 2, 3]".to_string()]);
    assert_eq!(run("let x = 1; x + 2"), "3");
    assert_eq!(run("function f() { return 5; } f()"), "5");
}

#[test]
fn syntax_and_runtime_limits() {
    assert_eq!(error_message("let x = ;").contains("SyntaxError"), true);
    assert_eq!(error_message("function f( {").contains("SyntaxError"), true);
    assert_eq!(error_message("'abc").contains("SyntaxError"), true);
    assert_eq!(error_message("const x;").contains("SyntaxError"), true);
    assert_eq!(
        error_message("function f() { return f(); } f()").contains("RangeError"),
        true
    );
    let mut engine = Engine::new();
    engine.set_step_limit(50_000);
    let error = engine.eval("while (true) {}").expect_err("loop should time out");
    assert_eq!(error.message().contains("RangeError"), true);
    let value = engine
        .eval("let r = 'none'; try { while (true) {} } catch (e) { r = 'caught'; } r")
        .expect("the timeout should be catchable");
    assert_eq!(engine.vm_mut().to_string(&value).unwrap(), "caught");
}

#[test]
fn recursion_and_closures_stress() {
    assert_eq!(
        run("function sum(n) { return n === 0 ? 0 : n + sum(n - 1); } sum(100)"),
        "5050"
    );
    assert_eq!(
        run("function sum(n) { return n === 0 ? 0 : n + sum(n - 1); } sum(500)"),
        "125250"
    );
    assert_eq!(
        run("const fns = []; for (let i = 0; i < 5; i++) { fns.push(() => i * i); } fns.map(f => f()).join(',')"),
        "0,1,4,9,16"
    );
    assert_eq!(
        run("function counter() { let n = 0; return { inc: () => ++n, get: () => n }; } const c = counter(); c.inc(); c.inc(); c.get()"),
        "2"
    );
    assert_eq!(
        run("function compose(f, g) { return x => f(g(x)); } compose(x => x + 1, x => x * 2)(5)"),
        "11"
    );
    assert_eq!(run("let x = 0; for (let i = 0; i < 1000; i++) x += i; x"), "499500");
}

#[test]
fn edge_cases() {
    assert_eq!(run("let a = 1, b = 2; [a, b] = [b, a]; a + ',' + b"), "2,1");
    assert_eq!(run("const o = {a: 1}; o.b ??= 5; o.a ??= 9; o.a + o.b"), "6");
    assert_eq!(run("let x = 0; x ||= 4; x &&= 7; x"), "7");
    assert_eq!(run("const o = {a: 1}; let n = 0; n += o.a; n"), "1");
    assert_eq!(run("const arr = [1, 2, 3]; arr[1] += 10; arr[1]"), "12");
    assert_eq!(run("let i = 0; const arr = [0, 0]; arr[i++] += 5; arr.join(',')"), "5,0");
    assert_eq!(run("const o = { x: 1 }; const { x, y = x + 1 } = o; x + y"), "3");
    assert_eq!(run("function f({a, b = 2}) { return a + b; } f({a: 3})"), "5");
    assert_eq!(run("function f([a, b]) { return a * b; } f([3, 4])"), "12");
    assert_eq!(run("const f = (a = 1, b = a + 1) => a + b; f()"), "3");
    assert_eq!(run("const o = { valueOf() { return 10; } }; o + 5"), "15");
    assert_eq!(run("const o = { toString() { return 'hi'; } }; `${o}!`"), "hi!");
    assert_eq!(run("String(null) + String(undefined)"), "nullundefined");
    assert_eq!(run("[1, 2, 3].map((x, i) => x + i).join(',')"), "1,3,5");
    assert_eq!(run("const s = new Set(); s.add(NaN); s.has(NaN)"), "true");
    assert_eq!(run("const m = new Map(); m.set(NaN, 1); m.get(NaN)"), "1");
    assert_eq!(run("let out = []; for (const [k, v] of new Map([['a', 1]])) out.push(k + v); out.join(',')"), "a1");
    assert_eq!(run("const o = {a: 1, b: 2}; Object.values(o).reduce((x, y) => x + y)"), "3");
    assert_eq!(run("JSON.parse(JSON.stringify({a: [1, 'x', true, null]})).a[1]"), "x");
    assert_eq!(run("'x'.repeat(0)"), "");
    assert_eq!(run("[].join(',')"), "");
    assert_eq!(run("Math.max()"), "-Infinity");
    assert_eq!(run("Math.min()"), "Infinity");
    assert_eq!(run("Number('0x10')"), "16");
    assert_eq!(run("parseInt('08')"), "8");
    assert_eq!(run("typeof Symbol"), "function");
    assert_eq!(run("(function() { return typeof arguments; })()"), "object");
    assert_eq!(run("const f = function g(n) { return n ? g(n - 1) + 1 : 0; }; f(4)"), "4");
}

#[test]
fn symbols() {
    assert_eq!(run("typeof Symbol('x')"), "symbol");
    assert_eq!(run("Symbol('a').toString()"), "Symbol(a)");
    assert_eq!(run("Symbol('a').description"), "a");
    assert_eq!(run("Symbol('a') === Symbol('a')"), "false");
    assert_eq!(run("Symbol.for('k') === Symbol.for('k')"), "true");
    assert_eq!(run("Symbol.keyFor(Symbol.for('k'))"), "k");
    assert_eq!(
        run("const s = Symbol('k'); const o = {}; o[s] = 42; o[s] + ':' + Object.keys(o).length"),
        "42:0"
    );
    assert_eq!(run("typeof Symbol.iterator"), "symbol");
    assert_eq!(
        run("const it = [1, 2][Symbol.iterator](); it.next().value + ',' + it.next().value + ',' + it.next().done"),
        "1,2,true"
    );
    assert_eq!(
        run("const o = { [Symbol.iterator]() { let i = 0; return { next: () => ({ value: i++, done: i > 3 }) }; } }; [...o].join(',')"),
        "0,1,2"
    );
}

#[test]
fn promises_and_async() {
    assert_eq!(
        logs("Promise.resolve(1).then(v => console.log(v)); Promise.resolve(2).then(v => console.log(v)); 'ok'"),
        vec!["1", "2"]
    );
    assert_eq!(
        logs("Promise.resolve(1).then(v => v + 1).then(v => console.log(v))"),
        vec!["2"]
    );
    assert_eq!(
        logs("Promise.reject('e').catch(e => console.log('c:' + e))"),
        vec!["c:e"]
    );
    assert_eq!(
        logs("Promise.all([1, Promise.resolve(2), 3]).then(v => console.log(v.join(',')))"),
        vec!["1,2,3"]
    );
    assert_eq!(
        logs("Promise.race([new Promise(() => {}), Promise.resolve('fast')]).then(v => console.log(v))"),
        vec!["fast"]
    );
    assert_eq!(
        logs("Promise.resolve('x').finally(() => console.log('fin')).then(v => console.log(v))"),
        vec!["fin", "x"]
    );
    assert_eq!(
        logs("async function f() { return 7; } f().then(v => console.log(v));"),
        vec!["7"]
    );
    assert_eq!(
        logs("async function f() { const a = await Promise.resolve(3); return a * 2; } f().then(v => console.log(v));"),
        vec!["6"]
    );
    assert_eq!(
        logs("let res; async function f() { const v = await new Promise(r => { res = r; }); console.log('got ' + v); return v; } const p = f(); console.log('pending'); res(9);"),
        vec!["pending", "got 9"]
    );
    assert_eq!(
        logs("async function f() { try { await Promise.reject('bad'); } catch (e) { return 'caught ' + e; } } f().then(v => console.log(v));"),
        vec!["caught bad"]
    );
    assert_eq!(
        logs("async function f() { throw new Error('boom'); } f().catch(e => console.log('rejected:' + e.message));"),
        vec!["rejected:boom"]
    );
    assert_eq!(
        logs("async function add(a, b) { return a + b; } (async () => console.log(await add(2, 3)))();"),
        vec!["5"]
    );
}

#[test]
fn generators() {
    assert_eq!(
        run("function* g() { yield 1; yield 2; return 3; } const it = g(); [it.next().value, it.next().value, it.next().value, it.next().done].join(',')"),
        "1,2,3,true"
    );
    assert_eq!(
        run("function* g(n) { for (let i = 0; i < n; i++) yield i * i; } [...g(4)].join(',')"),
        "0,1,4,9"
    );
    assert_eq!(
        run("function* g() { yield 'a'; yield 'b'; } let s = ''; for (const x of g()) s += x; s"),
        "ab"
    );
    assert_eq!(
        run("function* g() { const x = yield 1; yield x + 1; } const it = g(); it.next(); it.next(5).value"),
        "6"
    );
    assert_eq!(
        run("const o = { *gen() { yield 1; yield 2; } }; [...o.gen()].join(',')"),
        "1,2"
    );
    assert_eq!(
        run("function* g() { try { yield 1; } finally { console.log('cleanup'); } } const it = g(); it.next(); it.return(9).value"),
        "9"
    );
    assert_eq!(
        run("function* a() { yield 1; yield 2; } function* b() { yield 0; yield* a(); yield 3; } [...b()].join(',')"),
        "0,1,2,3"
    );
    assert_eq!(
        run("function* inner() { yield 'x'; return 5; } function* outer() { const r = yield* inner(); yield r; } [...outer()].join(',')"),
        "x,5"
    );
    assert_eq!(
        run("function* g() { yield* [1, 2]; yield* 'ab'; } [...g()].join(',')"),
        "1,2,a,b"
    );
}

#[test]
fn teardown_breaks_cycles() {
    use alloc::rc::Rc;
    let weak;
    {
        let mut engine = Engine::new();
        engine.eval("var a = { self: null }; a.self = a;").expect("script failed");
        let value = engine.global("a").expect("global missing");
        match value {
            crate::Value::Object(obj) => weak = Rc::downgrade(&obj),
            _ => panic!("expected object"),
        }
    }
    assert!(weak.upgrade().is_none(), "cycle survived engine drop");
}
