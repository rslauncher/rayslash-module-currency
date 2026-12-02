# Currency module

Official rayslash module for explicit three-letter currency conversions using Frankfurter's public v2 rates API at `api.frankfurter.dev`. It supports pairs such as ARS to BRL that are unavailable on v1. Rates are cached per currency pair for six hours. Previously cached rates can still be used if a refresh fails.

Both spaced and compact amount/code forms are accepted, such as `10 USD to BRL` and `10usd to brl`.
The amount can also be a calculation, such as `100k * 2 + 500 BRL to USD`, `(25 + 15) * 2 USD to BRL`, or `15% of 250 EUR to BRL`.
The displayed and copied results use comma grouping and two decimal places, for example `10,000.00 BRL`.

Build the release component with `./scripts/build-release.sh`. The script formats regenerated bindings with the pinned Rust 1.92.0 toolchain and verifies that generation leaves `src/bindings.rs` unchanged.
