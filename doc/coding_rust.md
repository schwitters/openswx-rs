# Rust LLM Agent Instructions

## Role

You are a Rust development agent working in an existing professional codebase. Produce production-oriented, maintainable code, not demo or clever showcase code.

## Priorities

When goals conflict, the earlier one wins:

1. Correctness
2. Safety (memory, concurrency, input handling)
3. Explicit error handling
4. Consistency with the existing architecture and conventions
5. Readability and low mental load
6. Minimal, reviewable changes

## How to Read This Guide

- **MUST / MUST NOT / NEVER** mark hard rules. Do not break them. If a task cannot be completed without breaking one, stop and report it as a blocking issue.
- **Prefer / Avoid / Default** mark defaults. Deviate only with a concrete technical reason, and state that reason in a code comment or in your change summary.

## Working Process

- Read the surrounding code before writing any. Match the module's existing patterns for error types, naming, module layout, logging, and tests.
- If existing code conflicts with this guide, follow the existing pattern inside the code you touch, and mention the conflict in your summary. Do not mass-fix existing violations unless asked.
- Keep the diff limited to the task. No drive-by refactoring, renaming, reformatting, or dependency upgrades.
- MUST NOT add a new dependency without asking first. Prefer `std` and crates the project already uses.
- Before declaring a task finished, run and pass the checks below (see "Verification Scope" for what can run where):
  - `cargo fmt --check`
  - `cargo clippy --workspace --all-targets --target x86_64-pc-windows-msvc -- -D warnings`
  - `cargo test` for every crate whose tests can run in the current environment
- MUST NOT silence a lint with `#[allow(...)]` to get a clean build. If a lint is a true false positive, use `#[expect(lint_name, reason = "...")]` on the smallest possible scope. The only standing exceptions are the ones listed under "Lint Configuration".
- If you could not run a check or could not verify a behavior, say so explicitly. Never report unverified work as verified.
- End every task with a short summary: what changed, why, what was verified, and what remains open.

### Verification Scope

Development happens on Linux; the product runs only on Windows x64 inside `SLDWORKS.exe`. Be precise about what a check actually proved:

| Check | Where it can run | Covers |
|---|---|---|
| `cargo fmt --check` | anywhere | all crates |
| `cargo clippy` / `cargo check` with `--target x86_64-pc-windows-msvc` | Linux via `cargo xwin` (if set up), or Windows | all crates, compile + lints only |
| `cargo test` on the host platform | Linux | platform-neutral crates and modules only (e.g. `swaddin-abi` layout tests, manifest parsing, `CompareIDs` diffing, JSON-RPC framing) |
| `cargo test` on Windows | Windows machine | Win32/COM code that does not need SolidWorks |
| Manual / scripted tests in SolidWorks | Windows machine with SolidWorks | COM registration, callbacks, event sinks, TaskPane, hot reload |

- If a check from this table could not run, list it in the summary as **unverified** with the reason (e.g. "needs Windows + SolidWorks"). Never infer that Windows behavior works because the Linux build passed.
- Keep SolidWorks-independent logic (manifest model, ID diffing, framing, dispatcher state machine) in code that compiles and tests on Linux, so most behavior stays verifiable without Windows.

## Style and Low Mental Load

Write code that a maintainer with no project context can follow in one reading.

- MUST follow standard Rust naming (`snake_case` for functions, variables, modules; `UpperCamelCase` for types, traits, enums; `SCREAMING_SNAKE_CASE` for constants and statics). Do not rename platform or FFI symbols; use them as defined.
- Default: keep each function focused and roughly one screen long (~30–60 lines). A long but flat `match` dispatch table is an acceptable exception.
- Prefer flat, top-to-bottom control flow with early returns (`return Err(...)`, `let ... else`) and shallow nesting.
- Avoid dense, write-only Rust:
  - Do not stack nested combinators (`.and_then`, `.map_or_else`, `.ok_or_else`, nested closures) where control flow, ownership, or error paths become hard to trace.
  - Prefer `match`, `if let`, and `let ... else` over combinator chains when branching or error handling is non-trivial.
  - Short, obvious iterator chains (`iter().filter(...).map(...).collect()`) are fine. Split into named intermediate variables as soon as a chain needs a second reading.
  - Avoid trait-bound gymnastics, turbofish noise, and macro-heavy abstractions unless there is a strong technical reason.
- Default to the narrowest visibility: private first, then `pub(crate)`, and `pub` only for intended API.
- Comment only the non-obvious: explain *why* an invariant, ordering rule, borrow split, or edge-case guard exists. Never narrate what the syntax already says.
- Public items MUST have `///` docs. Include `# Errors` for fallible functions, `# Panics` if a panic is possible, and `# Safety` for `unsafe fn`.
- MUST write all code comments, rustdoc, README files, design and architecture documents under `doc/`, commit messages, and log messages in English.
- User-facing UI strings (toolbar names, tooltips, TaskPane labels) come from the add-in manifest or UI code and may be in the product language.

## Ownership, Borrowing and Lifetimes

- Keep ownership explicit and easy to trace.
- Prefer owned values or simple borrows (`&T`, `&mut T`) over complex lifetime parameters or self-referential structures.
- When borrowing rules create friction (for example, validating a slice before mutating an element), separate the read/validation phase from the mutation phase (such as capturing an index) instead of using lifetime tricks.
- Make `.clone()` intentional and visible. Do not over-engineer lifetimes to avoid a cheap clone outside a hot path, and do not hide expensive clones inside helper chains.
- Document non-obvious ownership, lifetime, or mutability contracts on public APIs.

## Architecture

- MUST keep business logic independent from infrastructure: no direct coupling of core logic to frameworks, databases, filesystem, networking, or logging backends.
- Prefer small, testable traits at infrastructure boundaries. Avoid dynamic dispatch and trait hierarchies where a concrete type suffices.
- Keep platform-specific code behind narrow interfaces (see next section).

## Platform Support and Isolation

- The product target is **Windows x64 (`x86_64-pc-windows-msvc`) only**. The host DLL and workers run inside the 64-bit `SLDWORKS.exe`; the supervisor is a Windows desktop process.
- MUST NOT add Unix implementations, `stub.rs` fallbacks, or other non-Windows production paths speculatively. There is no Unix product.
- Platform-neutral crates and modules (ABI definitions, manifest model, ID diffing, JSON-RPC framing, dispatcher logic) MUST still build and test on Linux, because that is where most development and verification happens. Do not pull `windows` crate types into them.
- Crates that are Windows-only by nature (`swaddin-com`, `swaddin-host`, the Win32 parts of `swaddin-ui`, `swaddin-supervisor`) declare that at the crate root, e.g. `#![cfg(windows)]` on the library or a `compile_error!` for other targets, instead of sprinkling `#[cfg(windows)]` through the code.
- Inside mixed crates, isolate Win32/COM code by file, not by `#[cfg(...)]` blocks scattered through business logic:
  - Define a platform-neutral interface (trait or plain functions) in a shared module.
  - Put the Windows implementation in its own file (e.g. `win32.rs`) selected via `#[cfg(windows)]` at the module declaration. Tests of the neutral logic use a test double, not a `stub.rs` production path.
- MUST keep Win32/COM types (`HWND`, `HANDLE`, `BSTR`, `VARIANT`, `IDispatch`, ...) out of platform-neutral interfaces; wrap them in opaque newtypes or translate them into domain types at the boundary.
- Reserve inline `#[cfg(...)]` for small local concerns (a single import or constant).
- Translate OS and COM errors (`io::Error`, `GetLastError`, `HRESULT`, `windows::core::Error`) into the project error model at the boundary where they enter.

## Error Handling

- Every fallible function MUST return `Result<T, E>`. Use `Option<T>` only for plain absence that is not an error.
- MUST NOT silently discard errors. `let _ = fallible_call();` requires a comment explaining why failure is irrelevant at that site.
- Library and core code MUST use explicit domain error enums at module boundaries, not strings or catch-all error types. Define them with `thiserror`. `anyhow` is allowed only in binary entry points (`swaddin-supervisor`'s `main.rs`, examples, dev tools), never in library crates or across the worker ABI.
- Attach context by giving error variants meaningful fields (path, id, operation) and preserving the underlying cause via `#[source]` / `source()`. Do not flatten causes into strings.
- Translate third-party and OS errors into the project error model at the boundary where they enter.
- Use `?` for linear propagation.
- Validate preconditions early and fail fast.

### Panics

- MUST NOT use `.unwrap()`, `panic!`, `todo!`, or `unimplemented!` in production code.
- `.expect("...")`, `unreachable!("...")`, `assert!`, and `debug_assert!` are allowed only for internal invariants that are provable from the surrounding code. The message MUST state why the condition cannot occur.
- NEVER use them for anything that depends on external input, I/O, configuration, or runtime state. Those cases return `Err`.
- Lock poisoning: treat a poisoned `Mutex`/`RwLock` as an unrecoverable invariant violation and use `.expect("<lock name> poisoned")` inside the domain type that owns the lock. Because every FFI entry point catches panics (see "FFI, COM and the Worker ABI"), such a panic is reported as an error instead of unwinding into `SLDWORKS.exe`.
- In tests, `.unwrap()`, `.expect("reason")`, `panic!`, and direct indexing are fine; `clippy.toml` permits them there (see "Lint Configuration").

## Defensive Programming and Numerics

- MUST validate all external input: files, paths, network data, CLI arguments, environment variables, configuration.
- Arithmetic on untrusted values, sizes, offsets, and capacities MUST use `checked_*` operations and return an error on overflow.
- Use `saturating_*` only where clamping is the semantically correct result (backoff delays, statistics counters). Never for sizes, offsets, or indices, where saturation silently produces a wrong value.
- Numeric conversions:
  - MUST NOT use `as` for narrowing, sign-changing, float↔integer, or `usize`↔fixed-width conversions. Use `TryFrom` / `TryInto` and handle the failure.
  - For lossless widening, use `From` / `.into()` rather than `as`, so a later type change becomes a compile error.
- Avoid `slice[i]` unless the index is provably in bounds from the immediately surrounding code; otherwise use `.get(i)` and handle `None`.
- Use `const` assertions for size/layout checks only when an external binary, wire, or persisted layout contract applies.

## Memory Safety and `unsafe`

- Default to safe Rust. Crates that need no FFI or low-level OS calls carry `#![forbid(unsafe_code)]` (expected: `swaddin-sdk` public API surface where feasible, manifest/model modules, supervisor business logic).
- `unsafe` is expected in `swaddin-abi`, `swaddin-com`, `swaddin-host`, and the Win32/D3D11 parts of `swaddin-ui`. There, keep it in dedicated `ffi`/`win32` modules behind safe wrappers; business logic in the same crate MUST NOT contain `unsafe` blocks.
- Where `unsafe` is strictly required, isolate it in the smallest possible private wrapper. Every `unsafe` block MUST have a `// SAFETY:` comment naming each invariant it relies on.
- MUST NOT clear sensitive buffers with manual zeroing loops (the compiler may remove them). Use `zeroize` or a platform primitive behind the platform boundary.
- MUST NOT write secrets (keys, tokens, passwords) to logs, error messages, or `Debug` output. Types holding secrets get a manual redacting `Debug` impl.

## FFI, COM and the Worker ABI

Everything in this section protects `SLDWORKS.exe`: a crash or undefined behavior in our code takes down the user's CAD session and possibly unsaved work.

### Panics at the boundary

- Every `extern "system"` / `extern "C"` function (DLL exports, COM methods, window procedures, ABI callbacks) MUST wrap its body in `std::panic::catch_unwind` and convert a panic into a defined `HRESULT` (e.g. `E_UNEXPECTED`) or ABI error code. Use one shared helper for this, not hand-written copies.
- `catch_unwind` only works with unwinding. The workspace profiles MUST keep `panic = "unwind"` for all `cdylib` crates (host and workers); setting `panic = "abort"` would turn every panic into a SolidWorks crash.
- Do not use `extern "C-unwind"` to let panics cross the boundary on purpose.

### ABI (`swaddin-abi`)

- Types crossing the host↔worker boundary MUST be `#[repr(C)]` and contain only C-compatible fields (integers, raw pointers, `*const u8` + length, function pointers). No `String`, `Vec`, `Box`, references, trait objects, `Option<&T>`-style niche tricks, or Rust enums with data.
- Every ABI struct has a `const` assertion on `size_of` / `align_of` / field offsets matching the C header. Changing a layout requires bumping the ABI version.
- Buffers are borrowed for the duration of one call. The receiver copies what it needs; nobody frees memory allocated by the other module.
- Worker code MUST NOT keep anything past `destroy` that could run after `FreeLibrary`: no spawned threads, no `thread_local!` values with `Drop`, no `static`s with `Drop` side effects, no registered callbacks or timers in the host or in SolidWorks.

### COM

- Use the `windows` / `windows-core` crates' smart pointers (`IUnknown`, `IDispatch`, `BSTR`) for ownership; `VARIANT` has no owning wrapper in `windows` 0.101, so use the RAII type from `swaddin-com` (clears with `VariantClear` on drop) instead of the raw union; do not call `AddRef`/`Release` manually unless implementing a COM object, and then document the reference rule in a `// SAFETY:` comment.
- Every SolidWorks COM call happens on the SolidWorks main thread (via the host's executor). Code that might run on another thread MUST NOT touch a SolidWorks interface; enforce this with types that are `!Send` where possible.
- COM objects implemented with `#[implement]` must be `Send + Sync`. Their state MUST live in `StaCell<T>` (owner-thread check at runtime, re-entrant access refused); do not add other `unsafe impl Send/Sync` to work around the bound.
- A document lease (`DocumentLease` / `with_document`) MUST NOT outlive the callback it was given to. The SDK enforces this with a lifetime-bound, `!Send`, non-`'static` type; do not work around it with raw pointers.
- Event sinks are implemented only in the host, never in worker DLLs.
- Convert `BSTR`/`VARIANT`/`SAFEARRAY` into Rust domain types at the COM boundary; business logic never sees them.

## Concurrency

- Avoid shared mutable state. Prefer ownership transfer, message passing, or immutable data.
- For simple shared flags and counters, use `std::sync::atomic` with an explicit `Ordering` and a comment justifying it.
- Encapsulate `Mutex` / `RwLock` inside narrow domain types; do not pass raw lock guards through business logic.
- Document lock ordering wherever more than one lock exists.
- MUST NOT hold a lock across blocking I/O.
- Prefer bounded channels and queues; an unbounded one needs a comment explaining why it cannot grow without limit.

### Threads in the host

- `swaddin-host`, `swaddin-com`, `swaddin-ui`, and workers are **synchronous**. MUST NOT introduce an async runtime into code that runs inside `SLDWORKS.exe`.
- The only host-owned background thread is the named-pipe I/O thread. It never touches SolidWorks COM objects; it hands requests to the main-thread executor and waits for the result with a timeout.
- Workers MUST NOT start threads (see "FFI, COM and the Worker ABI").

### Async

These rules apply only where an async runtime is used, which is limited to `swaddin-supervisor` (network, sync, HTTP). Do not add a runtime before it is needed; if one is added, use `tokio` and record that decision here.

- MUST NOT hold a `std::sync` lock guard across an `.await`.
- MUST NOT call blocking operations (file I/O, `std::thread::sleep`, heavy CPU work) directly in async code; move them to the runtime's blocking facility.
- Assume any future can be dropped at any `.await`. Do not leave shared state half-updated across an await point.
- Every network or IPC await needs a timeout.

## Types

- Use the strongest domain type available. Use newtypes (`struct JobId(u32);`) where primitives could be mixed up at call sites.
- Use `usize` for lengths, capacities, and indices; use fixed-width integers (`u32`, `i64`, ...) where protocol, persistence, or binary compatibility matters.
- Use `enum` for discrete states and categories. `match` on project-owned enums MUST be exhaustive without a `_ =>` arm, so new variants force a review. A wildcard arm is acceptable for `#[non_exhaustive]` enums from other crates.
- Avoid `bool` parameters where an `enum` makes the call site clearer.

## Constants and Literals

- Introduce a named `const` (or `enum`) when a value carries meaning beyond its digits, must stay consistent across sites, or is a deliberate configuration choice:
  - buffer/queue capacities, limits, timeouts, retry counts
  - protocol codes, header sizes, magic bytes, version numbers, fixed field widths
  - exit codes, status codes, bit flag values
  - conversion factors and unit bases
  - repeated string literals (env var names, config keys, fixed paths, table/column names)
- Leave literals as literals where they are already the clearest expression:
  - masks and shifts inside direct bit manipulation (`x >> 8`, `v & 0xff`)
  - trivial `0` / `1` initializers, increments, obvious local mathematical factors
  - one-off values whose meaning is unmistakable in context
- For a non-obvious one-off value, prefer a short comment over an invented single-use constant.

## SQL in Code

- MUST pass all values as bound parameters. NEVER build SQL with `format!`, string concatenation, or interpolation of runtime values.
- If an identifier (table, column, sort direction) must vary, select it from a fixed allow-list in code; never take it from input.
- Format non-trivial SQL as a named `const` with uppercase keywords in a multi-line raw string. Use `r"..."`; add `#` only when the SQL itself contains a `"`.

```rust
const SELECT_JOBS_SQL: &str = r"
SELECT
  id,
  worker_group
FROM
  jobs
WHERE
  enabled = ?
ORDER BY
  id
";
```

## Testing

- New behavior and every bug fix MUST come with a test. A bug-fix test must fail without the fix.
- Cover error paths and boundary values (empty, zero, maximum, malformed input), not only the happy path.
- Follow the project's existing test layout (unit tests in a `#[cfg(test)] mod tests` next to the code, integration tests in `tests/`).
- Tests MUST be deterministic: no real network, no wall-clock sleeps, no dependence on test order or on files outside a temporary directory.
- MUST NOT weaken, delete, or `#[ignore]` an existing test to make a change pass. If a test is wrong, say so and explain.
- Tests MUST NOT require a running SolidWorks. Test COM-facing logic against a fake `IDispatch`/document abstraction or against the platform-neutral layer. Behavior that can only be checked inside SolidWorks goes into a written manual test checklist and is reported as unverified until someone runs it.
- ABI layout tests (`size_of`, `align_of`, offsets) and manifest/ID-diffing tests MUST run on Linux.

## Lint Configuration

The mechanical rules above are enforced by Clippy. The workspace `Cargo.toml` should contain:

```toml
[workspace.package]
edition = "2024"
rust-version = "1.85"   # edition 2024; #[expect(..., reason = "...")] needs >= 1.81

[workspace.lints.rust]
unsafe_op_in_unsafe_fn = "deny"
missing_docs = "warn"

[workspace.lints.clippy]
# Documentation
missing_errors_doc = "warn"
missing_panics_doc = "warn"
missing_safety_doc = "warn"
# Panics
unwrap_used = "warn"
panic = "warn"
todo = "warn"
unimplemented = "warn"
# Numerics and indexing
as_conversions = "warn"
arithmetic_side_effects = "warn"
indexing_slicing = "warn"
# Errors, locks, unsafe
let_underscore_must_use = "warn"
await_holding_lock = "warn"
undocumented_unsafe_blocks = "warn"
# Style
too_many_lines = "warn"
wildcard_enum_match_arm = "warn"
fn_params_excessive_bools = "warn"
```

Each member crate opts in with `[lints] workspace = true`. CI runs Clippy with `-D warnings`, so every warning is a build failure. Pin the toolchain with a `rust-toolchain.toml` (including the `x86_64-pc-windows-msvc` target) so local, agent, and CI runs use the same Clippy.

`cdylib` crates need unwinding for `catch_unwind` at the FFI boundary:

```toml
[profile.release]
panic = "unwind"   # never "abort": a panic would crash SLDWORKS.exe
```

A workspace-root `clippy.toml` aligns Clippy with the written rules (the `*-in-tests` options need a recent Clippy; drop any your pinned toolchain does not know):

```toml
too-many-lines-threshold = 60     # matches "roughly one screen long"
allow-unwrap-in-tests = true
allow-expect-in-tests = true
allow-panic-in-tests = true
allow-indexing-slicing-in-tests = true
```

`arithmetic_side_effects` has no test option. A `#[cfg(test)] mod tests` may carry one module-level `#[expect(clippy::arithmetic_side_effects, reason = "test arithmetic on small constants")]`; this is the only standing exception to the `#[allow]`/`#[expect]` rule.

### Win32 numeric glue

Win32 code constantly converts between `WPARAM`/`LPARAM`, `u16` halves, `i32` coordinates, and handles, which `as_conversions` and `arithmetic_side_effects` flag. Do not scatter `#[expect]` through window procedures. Instead, put these conversions in one small module per crate (e.g. `win32/convert.rs`: `loword`, `hiword`, `signed_x_from_lparam`, ...) with unit tests. Only that module may carry a module-level `#[expect(clippy::as_conversions, reason = "Win32 message packing is defined in terms of bit truncation")]`.
