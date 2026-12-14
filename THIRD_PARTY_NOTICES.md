# Third-party notices

`dokku-ui` itself is MIT-licensed (see [`LICENSE`](LICENSE)). This file
covers the non-crate material bundled in the repository and the release
image. Rust crate dependencies are pinned in [`Cargo.lock`](Cargo.lock);
their individual licenses are enforced in CI by `cargo-deny` (see
[`deny.toml`](deny.toml)).

## Vendored JavaScript

### htmx — `static/js/htmx.min.js` (2.0.4)

Vendored verbatim from
<https://github.com/bigskysoftware/htmx/releases/tag/v2.0.4> so the UI works
without a CDN. htmx is distributed under the Zero-Clause BSD license
(0BSD):

> Permission to use, copy, modify, and/or distribute this software for
> any purpose with or without fee is hereby granted.
>
> THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL
> WARRANTIES WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES
> OF MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE
> FOR ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY
> DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN
> AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT
> OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
> SOFTWARE.

## Build-time tools (not shipped in the runtime image)

### Tailwind CSS standalone CLI

Both Dockerfiles download the pinned Tailwind CSS v4.3.3 standalone binary
to build `static/css/app.css` at image-build time. The binary itself is not
copied into the runtime image; only the generated CSS is. Tailwind CSS is
MIT-licensed: <https://github.com/tailwindlabs/tailwindcss/blob/main/LICENSE>

## Rust crates

All crates are resolved from crates.io via `Cargo.lock` and audited with
`cargo deny check` (`deny.toml`): only permissive licenses are allowed
(MIT, Apache-2.0, BSD-2/3-Clause, ISC, Unicode-3.0, and similar), with
license exceptions recorded inline in `deny.toml` if a transitive crate
needs one.
