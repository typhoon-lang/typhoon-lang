# Typhoon Language Specification
**Version 0.1 — Design Draft**

---

## Table of Contents

1. [Philosophy](#1-philosophy)
2. [Lexical Structure](#2-lexical-structure)
3. [Type System](#3-type-system)
4. [Memory Model](#4-memory-model)
5. [Declarations](#5-declarations)
6. [Statements](#6-statements)
7. [Expressions](#7-expressions)
8. [Pattern Matching](#8-pattern-matching)
9. [Error Handling](#9-error-handling)
10. [Ownership and Liveness](#10-ownership-and-liveness)
11. [Concurrency](#11-concurrency)
12. [Modules](#12-modules)
13. [FFI and Unsafe](#13-ffi-and-unsafe)
14. [Standard Library](#14-standard-library)
15. [Runtime Architecture](#15-runtime-architecture)
16. [Networking Layer](#16-networking-layer)
17. [Implementation Plan](#17-implementation-plan)
18. [Open Questions](#18-open-questions)

---

## 1. Philosophy

Typhoon is a systems language built around four principles working together:

**Correctness by construction.** Errors are values. Null does not exist. Pattern matching is exhaustive. The type system makes illegal states unrepresentable.

**Ownership without ceremony.** What a method can change has exactly one owner at a time; everything else is a value and shared freely (§10). There are no garbage collectors, no borrow annotations, and no lifetime parameters in the common case. Region inference handles what Rust requires you to spell out.

**Mutation is explicit and local.** External state changes are expressed through merge expressions that consume and replace bindings. Internal mutation inside a function body is unrestricted. The boundary between the two is enforced by the type system.

**Performance is a first-class concern.** Stack and heap allocation are decided by the compiler, not the programmer. The runtime uses per-task slab allocation with zero global heap contention. Linear types enable LLVM alias analysis across the entire program.

---

## 2. Lexical Structure

### Keywords

```
let  mut  fn  struct  enum  interface  impl  extend  newtype
match  if  else  for  while  return  in  where  conc  select  join  recv
unsafe  use  true  false  as
```

### Operators

```
+   -   *   /   %                 arithmetic
==  !=  <   >   <=  >=            comparison
&&  ||  !                         logical
&   |   ^   <<  >>                bitwise
=   +=  -=  *=  /=                assignment (mut bindings only)
|>                                pipe
?                                 try / monadic bind
...                               spread (merge expressions only)
..                                range (`for` loops only)
->                                return type annotation
=>                                match arm
::                                path separator
&                                 borrow (FFI only)
```

### Literals

```
42           IntLit   (Int32 default)
42i64        IntLit   (explicit Int64)
42u8         IntLit   (explicit Int8, for FFI/layout)
3.14         FloatLit (Float32 default)
3.14f64      FloatLit (explicit Float64)
true  false  BoolLit
"hello"      StrLit   (UTF-8, static — lives in rodata)
"Hi {name}"  StrLit   (interpolated — compiler expands at call site)
[1, 2, 3]    ArrayLit
```

### Comments

```
// single line comment
/* block comment */
/// doc comment — attached to the next declaration
```

### Identifiers

Identifiers begin with a letter or underscore, followed by letters, digits, or underscores. Types and variants use `PascalCase`. Functions, variables, and fields use `snake_case`. Constants use `SCREAMING_SNAKE_CASE`.

---

## 3. Type System

### Primitive Types

| Type     | Size     | Notes                                              |
|----------|----------|----------------------------------------------------|
| `Int8`   | 8-bit    | signed                                             |
| `Int16`  | 16-bit   | signed                                             |
| `Int32`  | 32-bit   | signed, **default integer type**                   |
| `Int64`  | 64-bit   | signed                                             |
| `Float16`| 16-bit   | IEEE 754 half precision                            |
| `Float32`| 32-bit   | IEEE 754 single precision, **default float type**  |
| `Float64`| 64-bit   | IEEE 754 double precision                          |
| `Bool`   | 1-bit    | `true` or `false`                                  |
| `Char`   | 32-bit   | Unicode scalar value                               |
| `Byte`   | 8-bit    | unsigned raw byte, used in IO and FFI              |

**Overflow behavior:** wraps in release builds, traps (runtime panic, delegated to Rust's panic runtime) in debug builds. Explicit methods `wrapping_add`, `saturating_add`, `checked_add` are available for precise control.

**Numeric coercion rules:**

- **Implicit widening is allowed.** A narrower integer or float type is automatically promoted to a wider type when the context requires it. This is always safe — no information is lost.
  ```typhoon
  let a: Int8  = 10
  let b: Int32 = 1000
  let c = a + b   // a implicitly widened to Int32; c is Int32
  ```
- **Implicit narrowing is a compile error.** Assigning a wider type to a narrower binding requires an explicit `as` cast. The compiler emits a warning at every narrowing cast reminding the programmer that truncation may occur.
  ```typhoon
  let big: Int32 = 1000
  let small: Int8 = big          // compile error: narrowing requires explicit cast
  let small: Int8 = big as Int8  // ok — compiler warning: possible truncation
  ```
- **Float ↔ Int conversions always require explicit `as`.** There is no implicit float-to-integer or integer-to-float promotion.
  ```typhoon
  let f: Float32 = 3.14
  let i: Int32   = f as Int32   // ok — truncates toward zero; compiler warning
  ```
- **Coercion hierarchy (widening direction):**
  ```
  Int8 → Int16 → Int32 → Int64
  Float16 → Float32 → Float64
  ```
  Cross-hierarchy (Int → Float or Float → Int) always requires `as`.

Widening applies **uniformly** at every type-check boundary: binary arithmetic, function-call argument positions, struct field assignment, and return-value unification. The compiler's `Solver::unify` permits widening whenever two integer (or two float) constructors are compared and one is wider than the other. Codegen emits the correct `sext`/`zext`/`fpext` cast at the call boundary so the LLVM IR matches the declared parameter type. The user never writes the cast; the cost is one extra instruction per widening call.

### The `Str` Type

`Str` is a **fat pointer** — a `(ptr: *const Byte, len: Int32)` pair. It does not own memory and never allocates. It is always a view into bytes that live somewhere else:

- **Static** — pointing into the binary's read-only segment (string literals).
- **Stack** — pointing into the current stack frame (local byte arrays cast to `Str`).

`Str` is immutable. There is no null terminator. Embedded null bytes are valid. String interpolation in literals (`"Hello, {name}"`) is expanded by the compiler at the call site into a `Buf` allocation when the result must be owned, or a stack-allocated `Str` when the lifetime is provably local.

A `{value}` in a text is a `Str`, a number or a `Bool`. A decimal number gets the fewest digits that read back as the same number: `0.1`, `1.0`, `1e+21`. `a + b` joins two `Str` into a new one; for anything else write `"{a}{b}"`.

`Buf` is the owned, growable string type used when text must be built dynamically:

```
Buf  =  { ptr: *mut Byte, len: Int32, cap: Int32 }  — heap allocated
```

### Collection Types

| Syntax     | Full Name      | Allocation | Notes                            |
|------------|----------------|------------|----------------------------------|
| `[T]`      | Array of T     | see §4     | grows with `+`                   |
| `Map<K,V>` | Hash map       | heap       | open-addressing, power-of-2 size |
| `Set<T>`   | Hash set       | heap       | implemented as `Map<T, ()>`      |

### Generic Types (Built-in)

```
Option<T>      = Some(T) | None
Result<T, E>   = Ok(T) | Err(E)
ref T         = shared, reference-counted heap pointer
chan<T>        = typed channel for inter-task communication
Tuple<A, B>    = (A, B)        two-element
Tuple<A, B, C> = (A, B, C)    three-element
```

### Compound Types

```typhoon
// Struct — product type
struct User {
  name: Str,
  age:  Int32,
  tags: [Str],
}

// Enum — sum type (algebraic data type)
enum Shape {
  Circle   { radius: Float32 },
  Rect     { width: Float32, height: Float32 },
  Triangle { base: Float32, height: Float32 },
}

// Newtype — zero-cost type wrapper
newtype UserId    = Int32
newtype ProductId = Int32
// UserId(42) and ProductId(42) are distinct types — cannot be mixed
```

### Interfaces

```typhoon
interface Display {
  fn show(&self) -> Str
}

interface Ord {
  fn cmp(&self, other: &Self) -> Int32
}

// Multiple bounds use +
fn print_sorted<T: Display + Ord>(items: [T]) { ... }

// An interface is also a type: a value of any type that implements it
let shapes: [Display] = [1, "two", User { ... }]
for s in shapes { println(s.show()) }
```

An interface can be the type of a value if every method takes `self` and says `Self` nowhere else, and neither the interface nor a method has type parameters. So `Ord` is only for bounds. A value becomes an interface value where that type is expected; it does not turn back. Interface values have one owner (§10) if any type that the program turns into one does.

A type parameter is checked for each type that it is used with, and the message names that type. A generic function that nobody calls is therefore only parsed, and its names are looked up.

`std::ord::Ord`, `std::display::Display` and `std::from::From` are in the standard library, with `Ord` and `Display` for numbers and text.

### Type Inference

typhoon uses bidirectional Hindley-Milner inference. Type annotations are optional in most positions:

```typhoon
let xs  = [1, 2, 3]                     // inferred: [Int32]
let m   = Map::from([("a", 1)])          // inferred: Map<Str, Int32>
let res = parse("21").map(|n| n * 2)    // inferred: Result<Int32, Str>
```

Annotate when inference is ambiguous or when you want to document intent:

```typhoon
let big: [Float32] = []
let id: UserId = UserId(42)
```

---

## 4. Memory Model

### Allocation Strategy

The compiler decides allocation based on two rules. The programmer does not choose.

**Rule 1 — mutability.**
A `let` binding is immutable. A `let mut` binding is mutable.

**Rule 2 — size stability.**
A type is *size-stable* if its size is fully known at compile time and cannot change (all primitive types, structs containing only size-stable fields).
A type is *size-dynamic* if it can grow at runtime (growable arrays `[T]` with `+`, `Buf`, `Map`, `Set`).

| Binding   | Type           | Allocation |
|-----------|----------------|------------|
| `let`     | size-stable    | **stack**  |
| `let`     | size-dynamic   | **heap**   |
| `let mut` | size-stable    | **heap**   |
| `let mut` | size-dynamic   | **heap**   |

The programmer never writes `new`, `Box`, `alloc`, or `free`. Memory is freed at the latest when its task ends, and in a loop already between two rounds (see below).

```typhoon
let point  = Point { x: 1.0, y: 2.0 }  // stack — immutable, size-stable
let mut p  = Point { x: 1.0, y: 2.0 }  // heap  — mutable
let nums   = [1, 2, 3]                  // heap  — immutable
let mut v  = [1, 2, 3]                  // heap  — mutable
v = v + 4                               // legal — v is mut, same as v += 4
v[0] = 9                                // legal — v is mut
let more = nums + 4                     // legal — a new array, nums is unchanged
// nums[0] = 9                          // compile error — nums is not mut
```

### The Slab Allocator

Each task owns a **private slab** — a contiguous virtual memory region reserved at task spawn time (default 4 MB, configurable). Allocation within a slab uses a bump pointer: incrementing a counter is the entire allocation cost.

Within a slab, a **size-class free list** handles mid-task deallocation of what the compiler drops:

- 8 size classes: 8, 16, 32, 64, 128, 256, 512 bytes, and one large-object class.
- Freed objects are returned to their size class and immediately reusable.
- Objects larger than 512 bytes are tracked individually.

At task end, the entire slab is reclaimed in a single operation — resetting the bump pointer to zero. No per-object free is required for task-scoped data.

**Loop rounds.** Each round of a loop is a region of its own. When a round ends, only the variables from outside the loop can still hold something it allocated. Those values stay, and the rest of the region is released:

```typhoon
let mut longest = ""
while true {
  let Ok(data) = socket.read(4096) else { break }
  let line = data.toStr()
  if line.length() > longest.length() { longest = line }
}   // the round is over: `longest` stays, all other lines go
```

So a server can run for years in one task. There is nothing to write for it, and no rule to follow. To find what stays, the runtime follows only the variables that the loop mentions, never the whole slab, and only once the rounds have allocated at least 64 KB and twice as much as it had to follow the last time. A loop that allocates nothing does not do any of this. Other tasks are not involved.

**Recursion.** A call of a function that can call itself is a region too: when it returns, its result stays and the rest of what it allocated is released. A call of itself that is the last thing a function does becomes a loop, and needs no stack. This too costs nothing until there is enough to release.

There is **no global heap contention**. Tasks never share slab memory except through channel transfer or `ref T`.

### Generation Tagging (Stale Pointer Detection)

Each slab allocation carries a **header cookie** — an 8-byte `SlotCookie` placed immediately before the user pointer:

```
[SlotCookie: generation] [user payload...]
```

Every `SlabArena` gets a `generation` that no other arena in the program has had. Every allocation writes it into its cookie. When a task dies, `slab_arena_free()` **sets the arena's generation to 0** before releasing memory, and the next task to use that memory gets a new one. Any external pointer into the dead slab now carries a stale cookie; the next access (or explicit `slab_verify_generation()` check) detects the mismatch and aborts.

This is a **safety check**, not a garbage collection mechanism. It works without adding write barriers or scan overhead to the hot path. The cost is one integer compare on free/verify — allocation remains a pure bump-pointer increment.

### `ref T` — Shared Ownership

When data genuinely needs to be shared across tasks, wrap it in `ref T`:

```typhoon
let config = ref(Config::load())  // allocate a shared reference
let c2     = config.clone()       // cheap — increments reference count only
conc { worker(c2) }               // both tasks may read it
```

`ref T` allocates on the global allocator (not the slab) and is freed when its reference count reaches zero. The content of a `ref T` is always **immutable**. For shared mutable state, use `ref Mutex<T>` — mutability is explicit at the type level.

Use `ref T` sparingly — it is the only mechanism in Typhoon that escapes task-local memory.

---

## 5. Declarations

### Function Declaration

```typhoon
fn name<GenericParams>(params) -> ReturnType {
  body
}
```

```typhoon
// Simple function
fn add(a: Int32, b: Int32) -> Int32 {
  a + b
}

// Generic with interface bound
fn largest<T: Ord>(a: T, b: T) -> T {
  if a.cmp(b) >= 0 { a } else { b }
}
```

Parameters are always immutable copies from the caller's perspective. There are no mutable parameters and no output parameters.

The last expression in a function body is the implicit return value. `return` is available for early exit.

### Struct Declaration

```typhoon
/// A registered user account.
struct User {
  id:         UserId,
  name:       Str,
  email:      Str,
  age:        Int32,
  tags:       [Str],
  created_at: Timestamp,
}
```

Fields are ordered by the programmer. The compiler may reorder for alignment in the binary representation unless `@repr(C)` is specified.

### Enum Declaration

```typhoon
enum AppError {
  NotFound(Str),
  Unauthorized,
  Validation(Str),
  Io(IoError),
}

enum Command {
  Quit,
  Move { x: Int32, y: Int32 },
  Write(Str),
}
```

A variant is written `Command::Quit`, or `Quit` if no other name in the namespace is the same. Its fields are `Write(text)`, `Line(from, to)` or `Move { x, y }`, in values and in patterns. The enum's in-memory representation is a tagged union.

### Interface Declaration

```typhoon
interface Display {
  fn show(&self) -> Str
}

interface From<T> {
  fn from(value: T) -> Self
}

interface Hash {
  fn hash(&self) -> Int64
}
```

### Implementation

```typhoon
impl Display for User {
  fn show(&self) -> Str {
    "{self.name} (age {self.age})"
  }
}

impl From<IoError> for AppError {
  fn from(e: IoError) -> AppError {
    AppError::Io(e)
  }
}
```

A type may implement one interface for several types, as in `From<IoError>` and `From<DbError>`. Which one a call means follows from its arguments. `impl Display for T`, for all types, is not possible.

### Extension Methods

Add methods to any type, including built-in types. Constrained by interface bounds. One capital letter in the type, as in `[T]`, is a type parameter.

```typhoon
extend [T] where T: Ord {
  fn largest(&self) -> Option<T> {
    let mut largest = self[0]?
    for x in self { if x.cmp(largest) > 0 { largest = x } }
    Some(largest)
  }
}
```

### Newtype Declaration

```typhoon
newtype UserId    = Int32
newtype ProductId = Int32
newtype Email     = Str

// Construction requires explicit wrapping
let uid: UserId = UserId(42)

// The inner value is accessed via .0
let raw: Int32 = uid.0

// Newtypes do not implicitly coerce
fn get_user(id: UserId) -> Option<User> { ... }
// get_user(ProductId(42))  ← compile error: type mismatch
```

`UserId(n)` is also a pattern. A newtype gets methods of its own with `extend` or `impl`.

### Constants

```typhoon
const MAX_USERS: Int32 = 100
const LIMITS: [Int32] = [MAX_USERS, MAX_USERS * 2]
```

A constant is made of plain values, operators and other constants: no calls and no variables. It can be used in every function, and in a pattern if it is a number, text or `Bool`.

### Use Declaration

```typhoon
use std::collections::Map
use std::io::{read_file, write_file}
use http::{Server, Request, Response}
```

---

## 6. Statements

### Let Binding

```typhoon
let name: Type = expr   // immutable, type annotation optional
let mut name = expr     // may be assigned again
```

A `let` name always stands for the same thing. A `let mut` name may be assigned again, and so may its fields and elements. Assignment never changes anything outside the function, or what another name shows. What may be used after it is stored or passed on is decided by its type, not by `let` or `let mut` (see §10).

### Assignment

Only valid on `let mut` bindings:

```typhoon
let mut count = 0
count = count + 1
count += 1
```

`x += y` is only shorthand for `x = x + y`; `-=`, `*=` and `/=` work the same way, also for an element: `xs[i] += y` works out `i` once.

Assigning to a `let` binding or a parameter is a compile error.

Elements of a `let mut` array are assigned by index:

```typhoon
let mut xs = [1, 2, 3]
xs[0] = 9
```

An index outside the array aborts the program.

### Arrays Are Values

Arrays behave like numbers: `xs + z` is a new array with `z` at the end, `xs + ys` is a new array with the elements of both, and neither changes `xs`. When both sides have the same array type `+` joins them, so for `grid: [[Int32]]`, `grid + [1, 2]` adds one row and `grid + [[1, 2]]` joins. After `let mut ys = xs`, changing `ys` never changes `xs`, and the same holds for arrays passed to functions, stored in structs or captured by `conc`.

The compiler appends, joins and assigns in place when no other name can see the array, and copies it first otherwise.

### For Loop

```typhoon
for item in collection {
  // item is each element in turn
}
```

The loop looks at the collection, which is still there afterwards, unless the body gives away an element that has one owner (see §10). An array of values is gone through as it was when the loop started; an array of things with one owner cannot change during its loop.

`for (name, age) in people` takes each element apart; any pattern that always matches will do. Only arrays and ranges can be gone through today. The `Iter` interface for other collections is not built yet.

`for i in 0..4 { }` counts 0, 1, 2, 3: the end is left out, and both ends are worked out once, before the first round. They are integers; `i` gets the wider type of the two.

### While Loop

```typhoon
while condition {
  body
}
```

### Return

```typhoon
return expr    // early return
// or
expr           // last expression is implicit return
```

### Expression Statement

Any expression can be used as a statement for its side effect:

```typhoon
println("Hello")
ch.send(result)
```

---

## 7. Expressions

### Block

A block `{ stmt; ...; expr }` is an expression. Its value is the last expression. Blocks create a new scope.

```typhoon
let result = {
  let x = compute()
  let y = x * 2
  y + 1    // value of the block
}
```

### If Expression

Both branches must return the same type. An `if` or `if let` that is used as a value needs an `else`.

```typhoon
let label = if score >= 90 { "A" } else { "B" }

// Multi-line
let msg = if user.age >= 18 {
  "Welcome"
} else {
  "Access denied"
}
```

### Match Expression

Exhaustive by default. The compiler rejects patterns that don't cover all cases.

```typhoon
match shape {
  Shape::Circle   { radius }        => 3.14159 * radius * radius,
  Shape::Rect     { width, height } => width * height,
  Shape::Triangle { base, height }  => 0.5 * base * height,
}

// With guards
match result {
  Ok(n) if n > 0 => "positive",
  Ok(_)          => "non-positive",
  Err(e)         => "error: {e}",
}
```

### If-Let

Single-branch pattern match. Sugar for a `match` with one arm and a discard arm.

```typhoon
if let Some(admin) = find_admin(&users) {
  println("Admin: {admin.name}")
}
```

### Closure

```typhoon
let double = |x: Int32| x * 2
let greet  = |name: Str| "Hello, {name}"
let add    = |a, b| a + b       // types inferred from context
```

The body can be a block, and the result type can be given: `|n: Int32| -> Str { ... }`. `return` leaves the closure. The type is `(Int32, Str) -> Bool`, or `Int32 -> Bool` for one parameter. Functions and variants can be used as values of these types too: `map(names, length)`, `map(ids, Some)`.

A closure captures what its body names by the rules of a `conc` block (§11): it has its own copy of each value, made when the closure is made, and things with one owner are given away to it. It cannot assign to what it captured. It can run more than once, so it cannot give away or finish what it owns. Function values of one type have one owner if any closure of that type in the program owns something.

### Pipe Expression

`|>` passes the left-hand value as the first argument to the right-hand call:

```typhoon
let result = [1, 2, 3, 4, 5]
  |> filter(|x| x % 2 == 0)
  |> map(|x| x * 10)
  |> sum()

// Equivalent to:
let result = sum(map(filter([1,2,3,4,5], |x| x%2==0), |x| x*10))
```

Pipe is purely syntactic. It is eliminated during AST lowering before type checking.

### Merge Expression

The only mechanism for producing a modified copy of a struct or array from outside a function. The source stays as it was, except for fields with one owner that the merge does not replace: those move to the new struct (see §10).

```typhoon
// Struct merge
let user = User { name: "Alice", age: 30, tags: [] }
let user = { ...user, age: 31 }       // the name now stands for the new user
// println(user.name)  ← still valid — refers to the new user

// Nested merge
let company = { ...company, ceo: { ...company.ceo, age: 46 } }

// Array spread in merge
let cart = { ...cart, items: [...cart.items, new_item] }
```

The same name can only be declared again in the same block by a merge of itself, as above.

Merge is not a general mutation mechanism. It produces a new value from an old one. The compiler optimizes this to in-place mutation when no other name can see the old value.

### Try Expression (`?`)

Unwraps `Ok(v)` / `Some(v)` and returns `v`. On `Err(e)` / `None`, short-circuits the current function with the error, applying `From` conversion if needed.

```typhoon
fn load(path: Str) -> Result<Config, AppError> {
  let text = read_file(path)?           // IoError auto-converted via From
  let data = parse_toml(text)?
  Ok(decode_config(data))
}
```

### Join Expression

Submit multiple IO operations or tasks simultaneously. All arms start together; the expression resolves when all complete.

```typhoon
let (user, orders) = join {
  fetch_user(id),
  fetch_orders(id),
}
```

Semantics:
- `join` is a language construct, not a macro or method. It is a name everywhere but before `{`.
- It takes two or more values. Each arm is a task, so it follows the rules of `conc` (§11): what has one owner can go to one arm only, and `return` and `?` cannot leave the function from inside an arm.
- `join` returns all arm results; it does not implicitly cancel sibling arms.
- `join?` is deferred.

### Field Access

```typhoon
user.name
order.amount
company.ceo.age
```

### Index Expression

Array indexing returns `Option<T>` — out-of-bounds is not a panic, it is a `None`.

```typhoon
let first = items[0]         // Option<T>
let val   = items[i]?        // unwrap or propagate
```

### Struct Initialization

```typhoon
let user = User {
  id:    UserId(1),
  name:  "Alice",
  email: "alice@example.com",
  age:   30,
  tags:  ["admin", "beta"],
  created_at: now(),
}
```

---

## 8. Pattern Matching

Patterns appear in `match`, `let`, `for`, and `if let`.

### Pattern Types

```typhoon
_                          // wildcard — match anything, bind nothing
x                          // bind value to name x
42, "hello", true          // literal — match exact value
(x, y)                     // tuple destructure
User { name, age, .. }     // struct destructure; .. ignores remaining fields
Ok(v), Err(e)              // enum variant + payload binding
Some(n), None              // Option variants
[first, ..rest]            // array head/tail destructure
[a, b, c]                  // fixed-length array destructure
[first, .., last]          // `..` once per array, with a name or without; a name gets its own array
Move { x, y: height }      // field y under another name
Ok(n) if n > 0             // guard — pattern with additional condition
None | Err(_)              // or-pattern — match either
```

### Exhaustiveness

The compiler rejects non-exhaustive matches at compile time. Adding `_` as a final arm is the explicit "handle all remaining cases" escape hatch.

```typhoon
match cmd {
  Command::Quit         => break,
  Command::Move { x, y }=> move_to(x, y),
  Command::Write(text)  => print(text),
  // No _ needed — all variants covered
}
```

---

## 9. Error Handling

### `Result<T, E>`

The return type of any fallible operation. Either `Ok(value)` or `Err(error)`.

```typhoon
fn parse_age(s: Str) -> Result<Int32, Str> {
  match s.to_int() {
    Some(n) if n > 0 => Ok(n),
    Some(_)          => Err("age must be positive"),
    None             => Err("not a number"),
  }
}
```

### `Option<T>`

Replaces null entirely. Either `Some(value)` or `None`.

```typhoon
fn find_user(id: UserId) -> Option<User> {
  db.users.get(id)
}
```

### IoError

IO operations use a first-class error enum rather than raw integers:

```typhoon
enum IoError {
  NotFound(Str),          // ENOENT / ERROR_FILE_NOT_FOUND
  PermissionDenied,       // EACCES / ERROR_ACCESS_DENIED
  ConnectionReset,         // ECONNRESET
  ConnectionRefused,      // ECONNREFUSED
  TimedOut,               // ETIMEDOUT
  BrokenPipe,             // EPIPE / ERROR_BROKEN_PIPE
  Eof,                    // recv() returned 0 / orderly close
  Cancelled,              // operation cancelled via CancelToken
  OutputTruncated,        // format output exceeded buffer (temporary)
  Os(Int32),              // escape hatch for unmapped platform codes
}
```

The runtime maps `errno` / platform error codes to `IoError` at the FFI boundary. No IO API returns a raw integer error.

### Monad Operations

Both `Result` and `Option` support:

```typhoon
.map(fn)               // transform the Ok/Some value; pass Err/None through
.map_err(fn)           // transform the Err value; pass Ok through
.and_then(fn)          // chain — fn returns Result/Option (flatMap)
.unwrap_or(default)    // extract value or use fallback
.unwrap_or_else(fn)    // extract value or compute fallback lazily
.ok_or(err)            // Option<T> → Result<T, E>
.ok()                  // Result<T, E> → Option<T>
```

```typhoon
let name = find_user(UserId(42))
  .map(|u| u.name)
  .unwrap_or("anonymous")

let verified = parse_age("21")
  .and_then(|age| verify_adult(age))
  .map_err(|e| AppError::Validation(e))
```

### The `?` Operator

Monadic bind. Unwraps success or short-circuits with the error. Applies `From` conversion on the error type automatically.

```typhoon
fn process(id: Int32) -> Result<Receipt, AppError> {
  let user   = find_user(UserId(id)).ok_or(AppError::NotFound("user"))?
  let order  = db.orders.get(id)?
  let charge = payment::charge(user.card_id, order.amount)?
  Ok(Receipt { order_id: id, amount: order.amount })
}
```

### Typed Error Enums

```typhoon
enum AppError {
  NotFound(Str),
  Unauthorized,
  Validation(Str),
  Io(IoError),
  Database(DbError),
}

impl From<IoError> for AppError {
  fn from(e: IoError) -> AppError { AppError::Io(e) }
}

impl From<DbError> for AppError {
  fn from(e: DbError) -> AppError { AppError::Database(e) }
}
```

---

## 10. Ownership and Liveness

### The Three Rules

1. **If a method can change it, it has one owner. If nothing can change it, share it freely.**
   `Buf`, `File`, `Socket`, `Listener`, the two halves of a socket, and every struct, array, option or enum that holds one of them have one owner. Numbers, `Str`, and arrays, structs and options of those are values. Handles that are made for sharing, such as channels and `Stdout`, are the exception (see below).
2. **`=` needs `let mut`, whatever the type. A method call never does.** `x[0] = 6` changes the variable `x`, and no other name sees it. `b.push_str("a")` changes the `Buf` itself, also with a plain `let b`.
3. **A function or method only uses what you pass to it, unless it keeps it, finishes it or gives it away.** The compiler finds out which, through any number of calls. `close`, `split` and `toStr` finish it.

```typhoon
let a = "text"
let b = a                    // a value: both names can be used

let f = open("log.txt", 4)?
write_header(f)              // only uses f
let g = f                    // f is given away
// f.write("x")              ← compile error: `f` was given away on line 6
g.close()                    // finishes it
```

### What Gives Something Away

For a thing with one owner: `let b = a`, putting it in a struct, array or variant, `return`, `conc` and `send`. The old name cannot be used again, unless it is a `let mut` variable that is assigned first.

- Fields count separately. After `let w = h.write`, `h.read` is still there, but `h` as a whole is not.
- `match`, `if let`, `let … else` and `for` look without taking; `?` takes. Giving away a name they bind gives away that part.
- One element cannot be given away from an array. A `for` whose body gives away its element gives up the whole array.
- `{ ...r, file: g }` takes from `r` only the fields it does not replace.
- Everything named in a call, struct, array, variant or `+` goes away once all of it is evaluated, so `Msg { body: b, size: b.length() }` works. One call cannot get the same thing twice if it gives either away.
- A name that looks into a variable cannot be used after that variable is assigned. `xs += v` only adds, so names that look at an element of `xs` stay.

### Branches and Loops

After an `if` or `match`, what any branch gave away is gone, unless that branch left the code around it:

```typhoon
if done {
  f.close()
  return 0
}
f.write("more")              // fine: the branch that closed f returned
```

What the body of a loop gives away must be there again for the next round. Nothing with one owner can be given away or replaced in a guard, or to the right of `&&` and `||`, because that code may not run.

### Parameters

What a function gets cannot be assigned to. It returns a changed value, or makes a copy of its own with `let mut xs = xs`:

```typhoon
fn sum(nums: [Int32]) -> Int32 {
  let mut total = 0
  for n in nums { total += n }
  return total
}
```

A function may still call methods that change what it gets, such as adding to a `Buf`. The caller sees that, and still has the `Buf`.

### Closing

`close` ends the use of a file, socket or listener at once. One that nobody closed is closed when its owner lets go of it: at the latest when the owning task ends, and in a loop or recursion when it is released with what the rounds allocated (§4), perhaps some rounds later. One in a message that nobody receives, or that is sent to a closed channel, is closed too. So nothing stays open for ever, but call `close` when somebody waits for it.

### Shared Handles

Channels and other `ref` values, `Stdout`, `Stdin` and `Network` may be used through any number of names and in any number of tasks. `ref T` holds only values. One `print` or `println` is written at once and whole, and one `read_line` gives one whole line to one task.

---

## 11. Concurrency

### `conc` Blocks

`conc { }` spawns a lightweight coroutine. It follows the rules of §10 for every variable that its body names, `let` or `let mut`: the task gets its own copy of a value, made when the task starts, and things with one owner are given away to it. Of a struct, it takes only the parts that its body names.

```typhoon
let log = open("log.txt", 4)?
let mut i = 0
while i < 3 {
  conc { results_ch.send(work(i)) }  // each task has its own i
  i += 1
}
conc { log.write("started") }
// log.write("x")  ← compile error: `log` was given to a task on line 7
```

**Isolation.** Two tasks never share anything that can change. A task cannot assign to a variable from outside: it has its own copy, and sends a result on a channel. A task that waits for a variable to change, as in `while !stop {}`, therefore never ends.

What a task allocates is freed when the task ends, what a loop allocates between its rounds, or when a recursive call returns. Files and sockets that nobody closed are closed at the same time (§10).

Coroutines are **stackful** — each has its own 128 KB stack, of which only the pages it touches take up memory, below which a guard page turns an overflow into an error message. Stacks and the start of each task's slab are allocated in blocks of 64 tasks. They are multiplexed onto a fixed pool of OS threads by the M:N scheduler (one thread per hardware core by default).

Scheduling is cooperative at I/O operations (blocked `chan.recv()`, blocked `chan.send()`), and preemptive for CPU-bound coroutines that never yield.

### Channels

`chan<T>` is a typed, bounded channel. Sending copies a value, and gives away a thing with one owner. Without a capacity it has room for 4,096 messages. The capacity is a limit, not a size: a channel takes memory for the messages that wait in it, so a large one costs nothing while it is empty. A sender waits when the channel is full.

```typhoon
let ch = chan<Int32>()           // room for 4,096
let ch = chan<Int32>(16)         // room for 16
let ch = chan<Int32>(0)          // no room: send waits until somebody receives

// Send — blocks if channel is full
ch.send(value)             // Bool: false if the channel is closed

// Receive — blocks until a value is available
let value = ch.recv()      // Option<T>: None if the channel is closed and empty

// Nothing more will come
ch.close()

// Non-blocking variants never wait and return Option
let maybe = ch.try_send(value)  // Option<()>: None if the channel is full or closed
let maybe = ch.try_recv()       // Option<T>: None if the channel is empty
```

`close` is for the receivers: they still get what is in the channel, and then `None`. Tasks that wait in `recv` or `send` go on at once. Any user of a channel may close it, and closing it again does nothing. With several senders, close it after the last one is done, for example when each has reported on another channel. What is sent to a closed channel is lost, also when it has one owner.

```typhoon
conc {
  for job in list { jobs.send(job) }
  jobs.close()
}
while true {
  let Some(job) = jobs.recv() else { break }
  run(job)
}
```

A channel, with any messages still in it, is freed when nothing uses it any more. Its users are the tasks that created, captured or received it, each until it ends, and the messages that hold it. A channel created with `let` and only sent to, received from or captured by `conc` in its block stops being used by that task at the end of the block, so a loop can create one per iteration. Channels that hold each other in unread messages are not freed until the program ends.

**Deadlock.** When every task waits for a channel, none can ever go on. The program then says so and ends with exit code 2, like Go. It does not while a task waits for a file or a connection.

```
deadlock: all tasks are waiting, 1 to receive and 0 to send, and none is left to wake them. The usual cause is a channel that nobody closes.
```

### Select

Wait on multiple channels simultaneously. The first ready operation wins.

```typhoon
select {
  // val is what ch_a.recv() returns: Option<T>, None if the channel is closed and empty
  recv(ch_a) |> |val| handle_a(val),
  recv(ch_b) |> |val| handle_b(val),
  default    => {}    // non-blocking: proceed immediately if nothing ready
}
```

`select` without `default` blocks until at least one channel is ready. If several are, a random one is taken, so none can be left out for ever. A closed channel is always ready: leave it out once it gave `None`. `select` is an expression like `match`. Only `recv` can be selected, not `send`. `try_send` to a channel without room does not see a task that waits in `select`; use `send` there.

### A Complete Concurrency Example

```typhoon
fn process_orders(orders: [Order]) -> [Result<Receipt, AppError>] {
  let ch = chan<Result<Receipt, AppError>>(orders.len())

  for order in orders {
    let ch_ref = ch.clone()    // clone the channel handle — not the buffer
    conc {
      ch_ref.send(process_single(order))
    }
  }

  // Collect results in order
  orders.map(|_| ch.recv())
}

conc process_orders([{ID: "orderID"}])?
```

### Data Race Safety

Data races are **impossible by construction**:

- `conc` copies values and gives away what has one owner — no two coroutines can reach the same changeable thing.
- Channels do the same: the sender loses access to what has one owner.
- `ref T` content is immutable (mutation requires `Mutex<T>` wrapping, which is a separate type).
- The ownership check enforces all of the above at compile time.

---

## 12. Modules

### Namespace-Based, Not Path-Based

Typhoon uses **explicit namespace declarations**, not file-path-derived module names. A namespace is declared at the top of any `.ty` file. Multiple files may contribute to the same namespace. One file may declare only one namespace. The compiler collects all files with the same namespace declaration and treats them as a single logical unit.

This is the C++/C# model: the file system is a build concern, not a language concern.

```typhoon
// file: src/models/user.ty
namespace myapp::models

pub struct User { ... }
pub struct UserId = Int32
```

```typhoon
// file: src/models/order.ty — different file, same namespace
namespace myapp::models

pub struct Order { ... }
pub struct Receipt { ... }
```

```typhoon
// file: src/services/auth.ty
namespace myapp::services::auth

use myapp::models::{User, UserId}

pub fn verify(id: UserId) -> Result<User, AppError> { ... }
```

Both `User` and `Order` are accessible as `myapp::models::User` and `myapp::models::Order` — the compiler merged the two files into one namespace at build time.

### Namespace Rules

- A namespace declaration must be the first non-comment line in the file.
- Namespace names use `::` as separator. Segments are `snake_case` by convention.
- A namespace may have any depth: `myapp`, `myapp::core`, `myapp::http::routing`.
- Circular namespace dependencies are a compile error. The dependency graph must be a DAG.
- The root namespace for the standard library is `std`. Third-party packages declare their own top-level namespace.

### Visibility

Declarations are **private by default** — visible only within the same namespace. Mark public with `pub`:

```typhoon
namespace myapp::models

pub struct User {        // visible to any namespace that imports myapp::models
  pub name: Str,         // pub on fields individually
  age:      Int32,       // private — only accessible within myapp::models
}

pub fn create(name: Str, age: Int32) -> User { ... }  // public
fn validate_age(age: Int32) -> Bool { ... }           // private
```

### Imports

```typhoon
use std::io::{read_file, write_file}
use std::collections::{Map, Set}
use myapp::models::{User, Order}
use myapp::services::auth

// Import everything from a namespace (use sparingly)
use myapp::models::*
```

Imported names are available unqualified within the file. Without a `use`, the full path is always valid (not built yet):

```typhoon
let user = myapp::models::User { name: "Alice", age: 30, tags: [] }
```

### Entry Point

The program entry point is the `main` function in the `main` namespace. There must be exactly one `main` namespace per binary target.

```typhoon
namespace main

use std::io::println
use myapp::services::server

fn main(net: Network) -> Result<(), AppError> {
  server::run(net)
}
```

The program ends when `main` returns, with its value as the exit code. Tasks that are still running stop where they are, so `main` waits for the results it needs on a channel. What was printed before is always written whole.

### Project Manifest (`typhoon.toml`)

```toml
[project]
name    = "my-app"
version = "0.1.0"

[[bin]]
name      = "my-app"
namespace = "main"       // which namespace contains the entry point

[dependencies]
http = "1.2.0"
json = "0.8.0"
```

---

## 13. FFI and Unsafe

Typhoon uses Rust's FFI model verbatim.

### Declaring C Functions

```typhoon
@extern("C")
fn malloc(size: Int64) -> Ptr<Byte>

@extern("C")
fn free(ptr: Ptr<Byte>)

@extern("C")
fn memcpy(dst: Ptr<Byte>, src: Ptr<Byte>, n: Int64) -> Ptr<Byte>
```

### Raw Pointers

`Ptr<T>` is an unsafe raw pointer. The liveness checker does not track `Ptr<T>` values. Any function that takes or returns `Ptr<T>` is implicitly unsafe.

```typhoon
let p: Ptr<Byte> = unsafe { malloc(1024) }
unsafe { free(p) }
```

### Unsafe Blocks

`unsafe { }` opts out of all compiler safety guarantees within the block. It is the programmer's assertion that the contained code is correct by reasoning the compiler cannot perform.

```typhoon
unsafe {
  let raw = malloc(size_of::<User>())
  let user_ptr = raw as Ptr<User>
  ptr::write(user_ptr, User { ... })
}
```

### C-Compatible Layout

```typhoon
@repr(C)
struct CPoint {
  x: Float32,
  y: Float32,
}
```

Without `@repr(C)`, the compiler may reorder fields for alignment. `@repr(C)` preserves declaration order.

### Safety Convention

Any function containing `unsafe` or `Ptr<T>` in its body or signature must be documented with the invariants the caller must uphold. The standard library marks all such functions explicitly in their doc comments.

### Stdlib/C Runtime Boundaries

The standard library is split into a **Typhoon-written** upper layer (`crates/stdlib/src/std/*.ty`) and a thin **C runtime** (`crates/runtime/src/*.c`). The boundary is held by three LLVM IR annotations that the `.ll` parser reads to drive the type checker and codegen without hardcoding anything in Rust:

| Annotation | Meaning | Codegen effect |
|------------|---------|----------------|
| `@ty_ns Name::Method` | The declare belongs to namespace `Name::Method`. Lets `.ll` declares back Typhoon-side `impl` blocks without colliding with `.ty` source files. | Used for resolution only. |
| `@ty_sig fn Method(self, args) -> Ret` | Declares the **Typhoon-visible** signature of the function for the type checker. Codegen calls the entry point as if sources were always typed this way. | Sets `func_sigs` and `extern_fns` in `TypeRegistry`. |
| `@ty_out_result` | Marks a C function whose `void` return + trailing `Result*` parameter is the out-param ABI for `Result<T, E>`. | Codegen emits an `alloca %struct.Result…`, passes the pointer as the last arg, then `load`s the result. |

The compiler **does not** include any hardcoded lists of method signatures or function bodies. Every Typhoon-side `impl Foo { fn bar(self, ...) }` block is parsed from `.ty` source and codegen'd as a function body — no `__ty_method__*` wrappers needed in `.ll`. Networking methods stay as `.ll` `define` wrappers because the out-param C ABI for `Result<...>` is too complex to express directly in `.ty`.

C runtime exports are intentionally minimal:

- `ty_sys_write(fd: Int32, ptr: Str, n: Int64) -> Int64`
- `ty_sys_read(fd: Int32, ptr: Ptr<Byte>, cap: Int64) -> Int64`
- `ty_stdout_new()`, `ty_stdin_new()` — per-instance handle constructors. Each task prints from a buffer of its own, and a lock keeps each `print` whole. There is one `Stdin` for the program, so what was read ahead reaches whoever reads next.
- `ty_stdout_flush(self)`, `ty_stdout_getbuf(self) -> Buf` — instance methods.
- `ty_buf_new`, `ty_buf_push_byte`, `ty_buf_push_str`, `ty_buf_into_str`, `ty_str_len`, `ty_str_byte` — buffer + string primitives. All other formatting (integer-to-string, percent-spec parsing) is **pure Typhoon** in `crates/stdlib/src/std/io.ty`.

This split makes the dependency direction one-way: `.ty` stdlib may call C, but C knows nothing about Typhoon syntax or types — it provides only opaque handles and raw byte I/O.

### `Str` ABI delta

The spec describes `Str` as a fat pointer `(ptr, len)`. The current LLVM ABI is the simpler **NUL-terminated** `i8*` (matches C strings, simplifies FFI). This delta is tracked here so the `Str` definition above matches the implementation until the fat-pointer refactor lands.

- `ty_str_len(s: Str) -> Int64` and `ty_str_byte(s: Str, i: Int64) -> Int8` operate on the NUL-terminated representation.
- Strings may not contain embedded NULs.
- String literals in source map to `.rodata` static `i8*` constants.

Future versions may switch back to fat pointers without source-level change.

---

## 14. Standard Library

### Tier 1 — Core

Available in every module without import.

**`Str`**
```typhoon
.len() -> Int32
.is_empty() -> Bool
.contains(sub: Str) -> Bool
.starts_with(prefix: Str) -> Bool
.ends_with(suffix: Str) -> Bool
.split(sep: Str) -> [Str]
.trim() -> Str
.to_upper() -> Buf
.to_lower() -> Buf
.to_int() -> Option<Int32>
.to_float() -> Option<Float32>
.bytes() -> [Byte]
```

**`Buf`** (owned, growable string)
```typhoon
Buf::new() -> Buf
Buf::from(s: Str) -> Buf
.push(s: Str)
.as_str() -> Str
.len() -> Int32
```

**`[T]`** (array)
```typhoon
// Construction
[T]::new() -> [T]

// Access
.len() -> Int32
.is_empty() -> Bool
[i]  -> Option<T>
[i] = val            // `let mut` only
+ val: T -> [T]      // append one element
+ other: [T] -> [T]  // join

// Positional mutation (return new array, consume self)
.prepend(val: T) -> [T]
.map_at(i: Int32, fn: T -> T) -> [T]
.remove_at(i: Int32) -> [T]
.insert_at(i: Int32, val: T) -> [T]
.swap(i: Int32, j: Int32) -> [T]

// Search-based mutation
.update_first(pred: T -> Bool, fn: T -> T) -> [T]
.update_where(pred: T -> Bool, fn: T -> T) -> [T]
.remove_first(pred: T -> Bool) -> [T]
.remove_where(pred: T -> Bool) -> [T]

// Combinators
.map(fn: T -> U) -> [U]
.filter(fn: T -> Bool) -> [T]
.find(fn: T -> Bool) -> Option<T>
.any(fn: T -> Bool) -> Bool
.all(fn: T -> Bool) -> Bool
.count(fn: T -> Bool) -> Int32
.fold(init: U, fn: (U, T) -> U) -> U
.flat_map(fn: T -> [U]) -> [U]
.zip(other: [U]) -> [(T, U)]
.sorted() -> [T]   // requires T: Ord
.sorted_by(fn: (T, T) -> Int32) -> [T]
.reversed() -> [T]
.first() -> Option<T>
.last() -> Option<T>
.take(n: Int32) -> [T]
.drop(n: Int32) -> [T]
.chunks(n: Int32) -> [[T]]
.flatten() -> [U]  // T must be [U]
.dedup() -> [T]    // requires T: Eq
.clone() -> [T]    // deep copy
```

**`Map<K, V>`**
```typhoon
Map::new() -> Map<K, V>
Map::from(pairs: [(K, V)]) -> Map<K, V>
.get(key: K) -> Option<V>
.set(key: K, val: V) -> Map<K, V>
.remove(key: K) -> Map<K, V>
.update(key: K, fn: V -> V) -> Result<Map<K, V>, Str>
.contains(key: K) -> Bool
.keys() -> [K]
.values() -> [V]
.entries() -> [(K, V)]
.len() -> Int32
.is_empty() -> Bool
.merge(other: Map<K, V>) -> Map<K, V>           // right wins on conflict
.merge_with(other: Map<K, V>, fn: (V, V) -> V) -> Map<K, V>
.filter(fn: (K, V) -> Bool) -> Map<K, V>
.map_values(fn: V -> U) -> Map<K, U>
.clone() -> Map<K, V>
```

**`Option<T>`**
```typhoon
.map(fn: T -> U) -> Option<U>
.and_then(fn: T -> Option<U>) -> Option<U>
.unwrap_or(default: T) -> T
.unwrap_or_else(fn: () -> T) -> T
.ok_or(err: E) -> Result<T, E>
.is_some() -> Bool
.is_none() -> Bool
.filter(fn: T -> Bool) -> Option<T>
```

**`Result<T, E>`**
```typhoon
.map(fn: T -> U) -> Result<U, E>
.map_err(fn: E -> F) -> Result<T, F>
.and_then(fn: T -> Result<U, E>) -> Result<U, E>
.unwrap_or(default: T) -> T
.unwrap_or_else(fn: E -> T) -> T
.ok() -> Option<T>
.err() -> Option<E>
.is_ok() -> Bool
.is_err() -> Bool
```

**`IoError`**
```typhoon
enum IoError {
  NotFound(Str),
  PermissionDenied,
  ConnectionReset,
  ConnectionRefused,
  TimedOut,
  BrokenPipe,
  Eof,
  Cancelled,
  OutputTruncated,
  Os(Int32),
}
```

**`Mode`**
```typhoon
enum Mode {
  Read,
  Write,
  ReadWrite,
  Append,
  CreateWrite,
  CreateAppend,
}
```

**`SeekPos`**
```typhoon
enum SeekPos {
  Start(Int64),
  End(Int64),
  Current(Int64),
}
```

**`File`** (one owner)
```typhoon
fn fs::open(path: Str, mode: Mode) -> Result<File, IoError>

impl File {
  fn read(self, max: Int64) -> Result<Buf, Int32>
  fn write(self, buf: Buf) -> (File, Buf, Result<Int32, IoError>)
  fn read_vectored(self, bufs: [Buf]) -> (File, [Buf], Result<Int32, IoError>)
  fn write_vectored(self, bufs: [Buf]) -> (File, [Buf], Result<Int32, IoError>)
  fn seek(self, pos: SeekPos) -> (File, Result<Int64, IoError>)
  fn close(self) -> ()
}
```

`read` gives what comes next, at most `max` bytes and never more than 1 MB at once, and `Err(0)` at the end of the file.

**`Network` / `Listener` / `Socket`**
```typhoon
impl Network {
  fn listen(self, addr: Str) -> Result<Listener, IoError>
  fn connect(self, addr: Str) -> Result<Socket, IoError>
  fn split(self) -> (Network, Network)
}

impl Listener {
  fn accept(self) -> (Listener, Result<Socket, IoError>)
  fn close(self) -> ()
}

impl Socket {
  fn read(self, max: Int64) -> Result<Buf, Int32>
  fn write(self, s: Str) -> Result<Int32, Int32>
  fn read_vectored(self, bufs: [Buf]) -> Result<Int32, Int32>    // not built yet
  fn write_vectored(self, bufs: [Buf]) -> Result<Int32, Int32>   // not built yet
  fn split(self) -> SocketHalves        // { read: ReadSocket, write: WriteSocket }
  fn close(self) -> ()
}

impl ReadSocket {
  fn read(self, max: Int64) -> Result<Buf, Int32>
  fn read_vectored(self, bufs: [Buf]) -> Result<Int32, Int32>    // not built yet
  fn close(self) -> ()
}

impl WriteSocket {
  fn write(self, s: Str) -> Result<Int32, Int32>
  fn write_vectored(self, bufs: [Buf]) -> Result<Int32, Int32>   // not built yet
  fn close(self) -> ()
}
```

- `read` waits until something arrives and gives what there is, at most `max` bytes and never more than 1 MB at once. It gives `Err(0)` when the other side has closed, and the system's error code when something went wrong. Messages have no borders: one `write` can arrive in several reads.
- `write` writes all of it.
- Either side can `close`. What was written before still arrives, and then the other side's `read` gives `Err(0)`. Read first what the other side sent: with unread data left, the system may cut the connection and lose what you wrote last.
- `split` is for reading in one task and writing in another. Each half has one owner and is closed on its own. Closing the write half tells the other side that nothing more will come, while the read half can still read.

```typhoon
fn echo(socket: Socket) {
  while true {
    let Ok(data) = socket.read(4096) else { break }
    let Ok(n) = socket.write(data.toStr()) else { break }
  }
  socket.close()
}
```

A socket has one owner, so no other task can close it while its owner waits in `read`.

**`stdin` / `stdout` / `stderr`**
```typhoon
fn stdin::read_line() -> Result<Buf, IoError>
fn stdin::read_bytes(n: Int32) -> Result<Buf, IoError>
fn stdout::write(s: Str) -> Result<(), IoError>
fn stderr::write(s: Str) -> Result<(), IoError>
fn println(s: Str) -> ()
fn eprintln(s: Str) -> ()
```

### Tier 2 — Standard

Available via `use std::*`.

```typhoon
use std::io        // stdin, stdout, stderr, println, eprintln
use std::math      // abs, sqrt, pow, floor, ceil, round, min, max, PI, E
use std::time      // Timestamp, Duration, now(), sleep()
use std::fmt       // format!() macro for complex string building
use std::process   // exit(), env(), args()
use std::fs        // File, Mode, SeekPos, open, read, write, seek, close
use std::net       // Network, Listener, Socket, ReadSocket, WriteSocket
```

### Tier 3 — Ecosystem

Separate packages, included via `typhoon.toml`.

```typhoon
use json           // parse, serialize, zero-copy via StrView internally
use http           // Server, Client, Request, Response, Router
use test           // assert!, assert_eq!, test runner, bench!
```

### The `@derive` Macro

Auto-generates implementations for mechanical interface patterns:

```typhoon
@derive(Display, Eq, Ord, Hash, Clone, Patch)
struct Config {
  host:    Str,
  port:    Int32,
  timeout: Int32,
  debug:   Bool,
}

// @derive(Patch) generates:
struct ConfigPatch {
  host:    Option<Str>,
  port:    Option<Int32>,
  timeout: Option<Int32>,
  debug:   Option<Bool>,
}
// And: config.apply_patch(patch: ConfigPatch) -> Config
```

---

## 15. Runtime Architecture

### Coroutine Scheduler (M:N)

```
Hardware cores (N)
    ↕
OS Threads — one per core, pinned via thread affinity
    ↕
Work-stealing run queues — per-thread deque of ready coroutines
    ↕
Coroutines — stackful, 128 KB stack committed page by page, guard page below
```

Each `conc {}` creates a coroutine entry in the run queue of the spawning thread. Work stealing balances load — idle threads steal from busy threads' queues.

Scheduling is:
- **Cooperative** at `chan.recv()` (blocked), `chan.send()` (full channel), and IO suspension points
- **Preemptive** via POSIX signal (`SIGPROF`) for CPU-bound coroutines exceeding a time quantum (default 10ms)

### Per-Task Slab

```
Virtual address space per task:
  [slab_start ... bump_ptr ... slab_end]
  
  bump_ptr starts at slab_start
  Allocation = bump_ptr += align_up(size); return old bump_ptr
  Early free  = return to size-class free list
  Loop round  = move what outer variables hold, bump_ptr = where the loop began
  Task death = bump_ptr = slab_start (entire slab reclaimed in one op)
```

Default slab size: 4 MB. Configurable at task spawn:
```typhoon
conc(slab: 8mb) { ... }
```

**Generation tagging:** Each allocation carries a header cookie with the arena's generation counter. The generation is unique to the task, and its memory is reused by later tasks — any stale external pointer into the dead slab fails validation on next access (§4).

### IO Driver

A thin FFI bridge to:
- **Linux**: `io_uring` — completion-based, batched syscalls; `epoll` where the system forbids it, as many containers do
- **macOS**: `kqueue` — readiness-based, event-driven
- **Windows**: `IOCP` — completion port model

The scheduler owns IO. The scheduler polls the driver when no coroutine is runnable, receives a list of completed operations, and re-enqueues waiting coroutines. The driver knows nothing about coroutine stacks or run queues.

IO backends are selected at compile time and expose a common `submit`/`poll`/`shutdown` shape behind a function pointer table initialized once at startup.

### LLVM Backend

```
Typhoon AST
    ↓
IR Lowering      translate to LLVM IR with noalias, nonnull, readonly annotations
    ↓
LLVM Passes      inlining, vectorization, loop optimizations
    ↓
**Static Interface Resolution (Monomorphization)**

To maintain Maximum Throughput, Typhoon does not use VTables. An interface value is an enum of the types that the program turns into one, and a call of its method is a `match` on that. Function values work the same way: an enum of all closures and functions of that type, with what each captured.

*   **Compile-Time Expansion:** When a function uses a generic bound (e.g., `T: Display`), the compiler generates a unique version of that function for every concrete type used in the program.
*   **Inlining Potential:** Because the concrete type is known at the call site, LLVM can inline interface methods directly into the caller. This removes the branch-prediction penalty of a virtual call.
*   **Strict Typing:** The compiler validates that the concrete type implements all required methods of the `InterfaceDecl` before code generation.
    ↓
PGO (optional)   profile-guided optimization for hot path specialization
    ↓
Native binary / WebAssembly
```

Ownership provides LLVM with strong aliasing information. Every non-`ref` pointer gets `noalias`. The optimizer can freely reorder loads, eliminate redundant reads, and vectorize loops over arrays.

**Overflow:** In debug builds, integer arithmetic uses LLVM's `nsw`/`nuw` poison value semantics — overflow produces a trap. In release builds, wrap semantics are used.

---

## 16. Networking Layer

### Capability Model

Networking uses `Network` capability and the IO types with one owner from §14.

```typhoon
fn main(net: Network) -> Result<(), AppError> {
  let listener = net.listen("0.0.0.0:8080")?
  serve(listener)
}
```

A `Network` token cannot be created by user code — it can only be passed down from `main` or forked:

```typhoon
let (net_a, net_b) = net.split()    // fork into two restricted tokens
```

`Socket` has one owner. Using it in a `conc` block gives it to that task.

```typhoon
let socket = listener.accept()?
conc {
  handle_connection(socket)
}
// socket no longer accessible in this scope
```

### Zero-Copy HTTP Parsing

IO writes incoming bytes directly into the receiving coroutine's slab. The HTTP parser creates `Str` views into the slab buffer for method, path, and headers. No string copies occur during parsing.

```typhoon
// Internal representation — not exposed directly to user code
struct Request {
  method:  Str,          // view into slab buffer
  path:    Str,          // view into slab buffer
  headers: [Header],     // array of (Str, Str) views into slab buffer
  body:    [Byte],       // view into slab buffer
}

struct Header {
  name:  Str,
  value: Str,
}
```

Headers are stored in a small fixed-capacity array and searched via linear scan. For the typical HTTP request with 10–20 headers, a linear scan over a cache-hot array outperforms a hash map.

### Request Lifecycle

```
1. Accept     listener.accept() → Socket
2. Spawn      socket moved into conc block → new coroutine, new slab
3. Read       IO backend reads bytes directly into coroutine slab
4. Parse      resumable state machine creates Str views into slab
5. Dispatch   user handler receives &Request (view into slab — no copy)
6. Respond    Response built in slab, moved to IO driver
7. Nuke       coroutine exits → slab reset in O(1)
```

### Example Server

```typhoon
use http::{Server, Request, Response, Router}

fn handle(req: &Request) -> Response {
  match (req.method, req.path) {
    ("GET", "/health") => Response::ok("ok"),
    ("GET", "/users")  => {
      let users = db.users.all()?
      Response::json(users)
    },
    _ => Response::not_found(),
  }
}

fn main(net: Network) -> Result<(), AppError> {
  let listener = net.listen("0.0.0.0:8080")?
  println("Listening on :8080")

  loop {
    let socket = listener.accept()?
    conc { handle_connection(socket, handle) }
  }
}
```

---

## 17. Implementation Plan

### Phase 1 — Lexer and Parser

**Goal:** parse all Typhoon syntax; produce a concrete AST with source spans.

Key decisions to resolve in this phase:
- Operator precedence table (pipe `|>` binds lowest; `?` binds highest after field access)
- Disambiguation of `{ ...x, f: v }` merge expression vs `{ stmt; expr }` block
- String interpolation: lexer tokenizes `"hello {expr} world"` as a sequence of string parts and expression spans

Output milestone: all example programs in this specification parse without error.

---

### Phase 2 — Name Resolution and Type Inference

**Goal:** resolve every identifier to its declaration; infer all types via bidirectional HM.

- Name resolution builds a scope tree; all identifiers resolve to a canonical `DeclId`
- Type inference handles generics, interface bounds, `Result`/`Option` desugaring
- `?` operator desugared here: verified the enclosing function returns a compatible `Result`/`Option`
- `|>` eliminated here: rewritten to direct calls before IR lowering

Output milestone: all example programs type-check. Invalid programs produce clear type errors.

---

### Phase 3 — Liveness Checker

**Goal:** enforce the ownership rules of §10.

The checker walks each function once per loop round until nothing changes, and keeps for each variable which parts were given away, where and how. What a function takes from its parameters is inferred the same way over all functions together, until nothing changes. An error names the line, and the function in which it happened.

Output milestone: every ownership violation is caught with a clear error message. `tests/correctness/language/ownership.py` holds the programs that tried to break the rules.

---

### Phase 4 — LLVM Code Generation

**Goal:** produce correct native binaries for all example programs.

- Structs lowered to LLVM structs; fields sorted by decreasing alignment unless `@repr(C)`
- Stack allocation via `alloca` for `let` bindings of size-stable types
- Slab allocation (via `malloc` placeholder in this phase) for heap types
- `match` lowered to `switch` for integer patterns; decision trees for structural patterns
- `noalias` on all non-`ref` pointers; `nonnull` on all non-optional pointers
- Overflow: `nsw`/`nuw` in debug, wrapping in release

Output milestone: all example programs compile to native binaries and produce correct output. Typhoon is a real language at this point.

---

### Phase 5 — Slab Allocator and Scheduler

**Goal:** replace `malloc`/`free` placeholder with production runtime.

- Bump allocator with size-class free list per task slab
- Virtual memory reservation at task spawn; `mmap` on Linux/macOS, `VirtualAlloc` on Windows
- M:N scheduler: work-stealing deques, one OS thread per core
- Stackful coroutines: 128 KB stack committed page by page, `mprotect` guard page
- Cooperative yield at I/O operations and blocked channel operations
- Preemptive yield via `SIGPROF` timer for CPU-bound tasks
- `chan<T>` as a bounded ring buffer with coroutine waitlists

Output milestone: `conc` and `chan` examples run correctly under concurrent load. Allocator benchmarks favorably against `jemalloc` for short-lived allocation patterns.

---

### Phase 6 — IO and Networking

**Goal:** working HTTP server with zero-copy parsing and capability model.

- IO driver: `io_uring` or `epoll` on Linux, `kqueue` on macOS, `IOCP` on Windows — via thin Rust FFI bridge
- Read/write operations transparently yield to the coroutine scheduler
- `Network` capability token generated by the compiler's `main` entry point
- `Socket` has one owner, enforced by the ownership check
- HTTP/1.1 resumable state machine parser; `StrView` pointers into slab
- Header linear scan; no `HashMap` in the hot path
- `Response` builder writes directly into the slab; IO driver reads from slab

Output milestone: HTTP server handles 10,000 concurrent connections; benchmarks against Go `net/http` and Rust `hyper`.

---

### Phase 7 — Standard Library

Priority order:

```
Tier 1 (all programs need this):
  Str, Buf, [T], Map<K,V>, Set<T>, Option<T>, Result<T,E>
  std::io  (read_file, write_file, println, scan)

Tier 2 (practical programs):
  ref T, std::math, std::time, std::fmt, std::fs, std::process

Tier 3 (ecosystem):
  json, http (client), test, @derive
```

---

## 18. Open Questions

The following concerns are identified but deferred. They do not block the implementation phases above, but must be resolved before a stable 1.0 release.

**Recursive data structures (RESOLVED).** A type that holds itself directly, or in an `Option`, is a compile error that says to use an array: `struct Node { children: [Node] }` works.

**`select` ownership semantics.** `select` waits on multiple channels simultaneously. If two channels become ready simultaneously, one is chosen and the other is not. Only the chosen arm runs, so the arms follow the same rules as those of `match`.

**WebAssembly target differences.** Wasm has no threads in the base spec (threads require the Atomics proposal), no `mmap`, and no signal-based preemption. The scheduler and slab allocator need Wasm-specific implementations. This is a platform variant, not a language change.

**Numeric coercion (RESOLVED).** `Int8 + Int32` compiles silently via implicit widening (see §5 — Numeric coercion rules). Cross-family (Int↔Float) and narrowing still require explicit `as`. Codegen emits `sext`/`zext`/`fpext` at the call site when the actual argument is narrower than the parameter's declared type. Widening is invisible in source.

**Panic vs `Result`.** Some operations that cannot return `Result` (out-of-memory, stack overflow, divide by zero in release) need a panic mechanism. The design currently traps on overflow in debug. A full panic story — including panic hooks, stack unwinding vs abort — is needed before production use.

**`@derive` implementation mechanism.** `@derive` generates code at compile time. The compiler needs a macro expansion phase between parsing and type checking. Whether this is a built-in list of derivable traits or a general compile-time metaprogramming system is an open design question.
