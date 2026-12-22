# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Build Commands

```bash
# Build the WASM plugin (debug)
cargo build --target wasm32-unknown-unknown

# Build the WASM plugin (release)
cargo build --target wasm32-unknown-unknown --release

# Run tests (build the release WASM first: the lookup tests load it)
JACKETT_URL=https://jackett.example/ JACKETT_TOKEN=your_key cargo test

# Check code without building
cargo check
```

The lookup tests search a real Jackett server, given only by those two variables: never write an address or a key in the repo, which is public.

## Architecture

This is an Extism WebAssembly plugin that integrates with Jackett (a torrent indexer API aggregator). It implements the `rs-plugin-common-interfaces` plugin system.

### Plugin Capabilities

The plugin exposes these functions via `#[plugin_fn]`:

- **`infos()`** - Returns plugin metadata (name: "jackett_lookup", capabilities: Lookup + Request)
- **`lookup()`** - Searches Jackett for episodes or movies, returns torrent/magnet results (magnets are `permanent`; a torrent link carries the indexer token and isn't)
- **`process()`** / **`request_permanent()`** - Converts Jackett torrent links to magnet URIs, `unprocessed` and `permanent`: the server runs the request plugins again on the magnet (a debrid plugin reads it), and stores it for virtual libraries

### Key Patterns

- Uses custom MIME type `jackett/torrent` to identify requests that need processing
- API tokens are replaced with `#token#` placeholder in stored URLs for security, then restored during processing
- Episode queries use format `{serie} s{season:02}e{episode:02}` with `unidecode` for ASCII normalization
- Torrent files are converted to magnet URIs using `rs_torrent_magnet`

### Data Flow

1. `lookup()` queries Jackett API → returns `RsLookupSourceResult::Requests` with tokenized URLs
2. `process()` receives requests with `jackett/torrent` MIME → fetches torrent → converts to magnet URI
