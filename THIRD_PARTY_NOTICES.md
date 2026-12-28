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

### xterm.js — `static/vendor/xterm/` (`@xterm/xterm` 6.0.0, `@xterm/addon-fit` 0.11.0)

Vendored verbatim from the npm packages
<https://www.npmjs.com/package/@xterm/xterm> and
<https://www.npmjs.com/package/@xterm/addon-fit> so the interactive
terminal works without a CDN. xterm.js and addon-fit are distributed
under the MIT license; the upstream license text is kept alongside the
bundles in `static/vendor/xterm/LICENSE`:

> Copyright (c) 2017-2019, The xterm.js authors (https://github.com/xtermjs/xterm.js)
> Copyright (c) 2014-2016, SourceLair Private Company (https://www.sourcelair.com)
> Copyright (c) 2012-2013, Christopher Jeffrey (https://github.com/chjj/)
>
> Permission is hereby granted, free of charge, to any person obtaining a copy
> of this software and associated documentation files (the "Software"), to deal
> in the Software without restriction, including without limitation the rights
> to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
> copies of the Software, and to permit persons to whom the Software is
> furnished to do so, subject to the following conditions:
>
> The above copyright notice and this permission notice shall be included in
> all copies or substantial portions of the Software.
>
> THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
> IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
> FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
> AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
> LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
> OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
> THE SOFTWARE.

## Build-time tools (not shipped in the runtime image)

### Tailwind CSS standalone CLI

Both Dockerfiles download the pinned Tailwind CSS v4.3.5 standalone binary
to build `static/css/app.css` at image-build time. The binary itself is not
copied into the runtime image; only the generated CSS is. Tailwind CSS is
MIT-licensed: <https://github.com/tailwindlabs/tailwindcss/blob/main/LICENSE>

## Rust crates

All crates are resolved from crates.io via `Cargo.lock` and audited with
`cargo deny check` (`deny.toml`): only permissive licenses are allowed
(MIT, Apache-2.0, BSD-2/3-Clause, ISC, Unicode-3.0, and similar), with
license exceptions recorded inline in `deny.toml` if a transitive crate
needs one.
