# Warpgate UI redesign — implementation notes

Running log of decisions, deviations from the mockups, and open questions for
the design-system migration. [DESIGN.md](./DESIGN.md) is the authoritative
design system; this file records where the implementation departs from it and
why.

Newest entries at the top of each section.

---

## Phase log

| Phase | Status | Notes |
|---|---|---|
| 0 — Reconnaissance | ✅ done | Stack, serving model, API surface, routing map, theming, primitives. |
| 0.5 — Baseline | ✅ done | `DESIGN.md` moved to `design/`, this file seeded, bundle baseline captured. |
| 1 — Token layer | ✅ done | Tokens, both themes, fonts, `/styleguide`. +28.5 KB raw (+1.4%). |
| 2 — Primitives | ✅ done | 18 primitives + styleguide entries + primitive contrast audit. +0.4 KB raw. |
| 3 — Shell | ✅ done | Sidebar, top bar, breadcrumbs, command palette, fuzzy matcher, action registry. |
| 4 — Screen migration | not started | |
| 5 — Accessibility | not started | |
| 6 — Verification | **blocked** | Needs cargo, just, docker — none installed on the current machine. |

### Branching

Phases stack: each branches off its predecessor, all merging into
`redesign/design-system`, `main` untouched until the whole thing lands.
`VITE_NEW_UI` is the rollback mechanism, not git — it reverts the entire
user-visible redesign with an env var and no git operation.

| Phase | Branch |
|---|---|
| 0.5 | `redesign/design-system` |
| 1 | `redesign/phase-1-tokens` |
| 2 | `redesign/phase-2-primitives` |
| 3 | `redesign/phase-3-shell` |

---

## Bundle baseline (Phase 0.5)

Captured from a clean `npm ci` + `npm run build` at `b9b8528`, the commit
before any redesign work. Every later phase reports its delta against these
two numbers.

### A. Shipped to browser — excludes source maps

|  | raw | gzip | files |
|---|---:|---:|---:|
| JS | 1608.0 KB | 446.2 KB | 95 |
| CSS | 28.7 KB | 11.5 KB | 44 |
| Fonts | 328.1 KB | 241.4 KB | 10 |
| Other | 49.7 KB | 8.2 KB | 5 |
| **Total** | **2014.5 KB** | **707.2 KB** | **154** |

Per-entry eager load (first paint, lazy route chunks excluded):

| Entry | raw | gzip | chunks |
|---|---:|---:|---:|
| `src/admin/index.html` | 340.0 KB | 91.4 KB | 14 |
| `src/embed/index.ts` | 102.8 KB | 32.6 KB | 6 |
| `src/gateway/index.html` | 70.4 KB | 27.0 KB | 4 |

### B. Embedded in the Rust binary

`rust-embed` takes all of `warpgate-web/dist` with no include/exclude filter
([warpgate-web/src/lib.rs](../warpgate-web/src/lib.rs)), so source maps ship
inside the binary.

| | size |
|---|---:|
| `.map` | 5917.0 KB |
| `.js` | 1608.0 KB |
| `.otf` | 218.8 KB |
| `.woff` | 62.4 KB |
| `.woff2` | 46.9 KB |
| `.json` | 39.9 KB |
| `.css` | 28.7 KB |
| `.svg` | 7.3 KB |
| `.html` | 2.6 KB |
| **Total** | **7931.5 KB (7.75 MB)** |

**Source maps are 75% of embedded weight.** `sourcemap: true` stays untouched
per decision #3 — noted here as an observation, not a proposal.

### Fonts today

| Family | size | files | fate |
|---|---:|---:|---|
| CaskaydiaCove (OTF) | 218.8 KB | 2 | **keep** — carries the Powerline glyphs xterm.js needs |
| Work Sans | 91.5 KB | 6 | drop in Phase 1 |
| Poppins | 17.8 KB | 2 | drop in Phase 1 |

### Two costs worth knowing before Phase 1

- `theme.dark` + `theme.light` are **356.7 KB raw / 52.3 KB gzip of
  JavaScript** — 22% of all shipped JS. They are two complete Bootstrap
  builds, imported with `?inline` so the CSS arrives as a JS string and is
  swapped into a `<style>` tag at runtime. A CSS-custom-property token layer
  replaces both with one real stylesheet.
- `import '@fontsource/work-sans'` is a bare full-package import; the package
  holds 109 files and the build emits 6 (latin / latin-ext / vietnamese in
  woff2 + woff). Phase 1 should use per-subset imports
  (`@fontsource/ibm-plex-sans/latin-400.css`) so only requested weights ship.

Projected Phase 1 font delta, from measured `@fontsource` latin-woff2 sizes
(~20 KB per weight):

| Variant | Plex Sans 400/500/600/700 | Plex Mono 400/500 | Drop Work Sans + Poppins | Net |
|---|---:|---:|---:|---:|
| With Plex Mono | +80 KB | +40 KB | −109.3 KB | **≈ +11 KB** |
| Caskaydia as UI mono | +80 KB | 0 | −109.3 KB | **≈ −29 KB** |

Decision deferred to Phase 1 on measured numbers per decision #7. The ~40 KB
spread is the whole question; see [Open questions](#open-questions) for the
non-size factors.

---

## Phase 1 — bundle delta

Measured against the Phase 0.5 baseline. Both numbers reported separately
because `rust-embed` takes all of `dist/`, source maps included.

### Shipped to browser

| | baseline | Phase 1 | delta |
|---|---:|---:|---:|
| JS | 1608.0 KB | 1607.7 KB | −0.3 KB |
| CSS | 28.7 KB | 35.5 KB | **+6.8 KB** |
| Fonts | 328.1 KB | 350.3 KB | **+22.2 KB** |
| Other | 49.7 KB | 49.6 KB | −0.1 KB |
| **Raw total** | **2014.5 KB** | **2043.0 KB** | **+28.5 KB (+1.4%)** |
| **Gzip total** | **707.2 KB** | **730.7 KB** | **+23.5 KB (+3.3%)** |

### Embedded in binary

| | baseline | Phase 1 | delta |
|---|---:|---:|---:|
| Total | 7931.5 KB | 7961.1 KB | **+29.6 KB (+0.4%)** |

Both well inside the ±10% band (1813–2216 KB raw / 7138–8725 KB embedded).

### The theme.dark / theme.light line item

**Not yet reclassified. This is Phase 4's payoff, not Phase 1's.**

| | baseline | Phase 1 | change |
|---|---:|---:|---:|
| `theme.dark` + `theme.light`, counted as **JS** | 356.7 KB raw / 52.3 KB gz | 356.3 KB raw / 51.9 KB gz | unchanged |

These two chunks are complete Bootstrap builds imported with `?inline`, so
their CSS is carried as JavaScript string literals — 22% of all shipped JS is
stylesheet wearing a JS extension. Removing them would break every screen that
still renders through Bootstrap, which in Phase 1 is all of them, so the token
layer is purely additive here.

The reclassification lands when the last screen migrates at the end of Phase 4
and the Bootstrap theme bundles are deleted. Projected at that point:

- **−356 KB raw / −52 KB gz** leaves the JS column
- **+~25-35 KB raw** enters the CSS column as one real stylesheet (tokens plus
  primitive styles, gzipping far better than string-literal CSS and cacheable
  as a separate file rather than parsed as JS on every load)
- net **≈ −320 KB raw / −45 KB gz**, and the part that remains stops blocking
  the JS parse

That single change is larger than every other bundle movement in this project
combined, which is why it is tracked on its own line rather than inside a net
total.

### Fonts

| | baseline | Phase 1 |
|---|---:|---:|
| CaskaydiaCove (OTF, 2 files) | 218.8 KB | 218.8 KB — kept |
| Work Sans (6 files, woff+woff2) | 91.5 KB | removed |
| Poppins (2 files, woff+woff2) | 17.8 KB | removed |
| IBM Plex Sans (6 files, woff2) | — | 117.1 KB |
| IBM Plex Mono (1 file, woff2) | — | 14.4 KB |
| **Total** | **328.1 KB** | **350.3 KB (+22.2 KB)** |

Plex ships woff2 only. The outgoing packages shipped woff *and* woff2; every
browser that can run Svelte 5 supports woff2, so the duplicate was pure weight.

Weights shipped are the ones DESIGN.md's type roles actually use — 400, 500,
600. There is no 700 role, so 700 is not shipped; the three places that asked
for Poppins 700 (`EmptyState`, `GettingStarted`, `_theme.scss`'s page summary
bar) now ask for 600, which avoids synthetic bolding.

Subsets: latin + latin-ext for the UI face, since usernames and target
descriptions carry Central and Eastern European diacritics. Mono is latin only
— it renders hostnames, IPs, CIDRs, ports, fingerprints and UUIDs, which are
ASCII by definition.

---

## Phase 2 — bundle delta

| | Phase 1 | Phase 2 | delta |
|---|---:|---:|---:|
| Shipped raw | 2043.0 KB | 2043.4 KB | **+0.4 KB** |
| Shipped gzip | 730.7 KB | 730.8 KB | +0.1 KB |
| Embedded | 7961.1 KB | 7961.9 KB | +0.8 KB |

**Effectively zero, and that is expected.** No shipping code imports the
primitives yet — they exist only in `/styleguide`, which is stripped from
production by `import.meta.env.DEV`. The real cost arrives in Phase 4 as
screens migrate onto them, offset by Bootstrap components leaving at the same
rate.

Cumulative against the Phase 0.5 baseline: **+28.9 KB raw (+1.4%)**.

`theme.dark` + `theme.light` unchanged at **356 KB raw / 52 KB gz of JS that is
really CSS**. Still Phase 4's payoff; see the Phase 1 section for the
projection and the parse-blocking argument.

---

## Decisions

### D18 — Phase 5 completion criterion replaced
*Phase 3.*

The original criterion — "remove the three `svelte-check` a11y suppressions
and pass clean" — measured nothing. Svelte 5 renamed its warning codes from
hyphens to underscores and the flags were never updated, so
`a11y-no-static-element-interactions:ignore` never matched
`a11y_no_static_element_interactions`. Verified three ways: the rule fired on
a new component despite being listed; removing all three flags changed
nothing (0 warnings either way); and the underscore spellings changed nothing
either, because there was nothing left to suppress.

**The flags were deleted in Phase 3** rather than at Phase 5. A dead flag
tells the next reader that three categories of a11y warning are deliberately
tolerated, which was never true.

Replacement criterion:

- **axe-core reports zero violations** on every route, in both themes
- **a keyboard-only walk of every flow in the preserve-behaviour list** —
  session recording playback, live session streaming, in-browser SSH, RDP and
  VNC, TOTP enrolment, SSO redirect

### D15 — Typed-name confirmation is a new pattern, not an existing one
*Phase 3. Corrects a premise.*

The Phase 3 brief asked that destructive actions invoked from the palette get
"the same typed-name confirmation as everywhere else". **There is no
typed-name confirmation anywhere in the product.** All nine destructive flows
use native `window.confirm()`:

```
AccessRole.svelte  AdminRole.svelte  LdapServer.svelte  TargetGroup.svelte
Target.svelte      User.svelte       CredentialEditor.svelte
LoginProtection.svelte (×2)          CredentialManager.svelte
```

Every one is a single Enter away from committing.

`ui/ConfirmDialog.svelte` establishes the pattern. Two modes: a plain
confirm/cancel of the same weight as the `confirm()` it replaces, and — when
`confirmText` is set — a mode requiring the operator to type an exact string
before the destructive button enables. The typed mode is reserved for actions
reached *without deliberate navigation*, which today means the command
palette.

Comparison is exact rather than case-insensitive: the point is to make the
operator read the identifier of the thing they are about to destroy, and a
forgiving comparison defeats that. Leading and trailing whitespace is
forgiven because it comes from paste, not from misreading.

**Phase 4 migrates the nine `confirm()` call sites onto this.** Until then the
palette is the only thing using it.

### D16 — Sidebar labels are clipped, not removed
*Phase 3.*

In the 56px rail every item is icon-only. Rather than an `aria-label` on each
link, the visible label stays in the DOM and is clipped by CSS. The link's
accessible name is therefore always the same string a sighted user reads, and
cannot drift from it when someone renames an item — the failure mode of
parallel labels. A tooltip shows the same text on hover, which is
supplementary: it describes, it does not name.

Section headings collapse to a 1px rule rather than disappearing, so the
grouping survives, and are marked `aria-hidden` in that state since each link
already carries its own name.

The active item is marked with an inset 2px primary edge as well as a
background tone, so it stays identifiable in the rail where the label is gone.

### D17 — One permission list, gating three surfaces
*Phase 3.*

The sidebar (`shell/navItems.ts`), the action registry (`shell/actions.ts`)
and the palette's entity loader (`shell/entities.ts`) all gate on
`ADMIN_PERMISSIONS` keys from `admin/lib/store`. There is no second list, and
`requires` is typed as `AdminPermissionKey`, so a renamed permission is a
compile error rather than an item that silently never appears.

**Items are filtered, not disabled.** A greyed-out "Manage admin roles" still
tells the operator that the capability exists and that someone holds it.

In the entity loader the gate is on the *request*, not the rendering — the
palette must not fetch a list the operator has no right to see.

### D12 — Table wraps ItemList through two new snippet props
*Phase 2.*

`ui/Table.svelte` owns none of the data behaviour. ItemList keeps the RxJS
search debounce, pagination, adjacency grouping, persisted group collapse, the
search-force-expand rule, and the empty/loading states. Table adds exactly
five things: sticky header, sortable headers, density toggle, keyboard row
navigation, and row selection.

Making that possible needed two small additions to `common/ItemList.svelte`,
both optional and both backwards compatible:

- **`container?: Snippet<[Snippet, T[]]>`** — wraps the rendered rows, so a
  caller can supply real `<table><tbody>` markup instead of the default
  list-group div. Receives the items as well as the rows snippet, because the
  select-all checkbox in `<thead>` sits outside the row loop and still has to
  reflect them. Defaults to the existing div when omitted.
- **`searchInput?: Snippet<[string, (v: string) => void]>`** — replaces the
  built-in sveltestrap `Input` with the caller's own, without reaching into
  the debounce pipeline.

**Sorting is surfaced, not applied.** ItemList owns row order because grouping
is adjacency-based — sorting inside Table would silently break groups. `sort`
is a bindable prop; the caller feeds it into its own `load`. Third click on a
sorted header clears the sort rather than cycling back to ascending, so an
operator who sorted by mistake does not have to guess the original order.

**The roving tab stop is keyed, not indexed.** ItemList can reorder or regroup
rows underneath Table, and a captured integer index would quietly move the tab
stop to a different record. An effect re-seats it on the first row whenever the
row it was on disappears — a page change, a filter, a collapsed group.

### D19 — focusTrap: an ancestor bug with a symptom, and a sibling bug without one
*Phase 3, recording work done in Phase 2. Worth reading as a pair.*

**First half — found by driving it.** `focusTrap` marked every child of
`<body>` inert except the dialog node. That is correct only when the dialog is
a direct child of body. These dialogs are **not portalled** — they render
inline at their component's position in the tree, inside `#app`. So the action
was marking the dialog's own ancestor inert, which makes the dialog inert too.

The consequence was total and silent: focus never entered the dialog, Tab was
never trapped, and Escape restored focus to `<body>`. Nothing threw, nothing
looked wrong in a screenshot, and clicking still worked — so a visual review
would have passed it. It surfaced only because the Phase 2 verification script
asserted `dialog.contains(document.activeElement)` after opening a Drawer, and
got `false`.

Fixed by walking the ancestor chain from the dialog to `<body>` and marking
each ancestor's *siblings*, which is the true complement of the dialog.

**Second half — found by reasoning, with no symptom at all.** The scrim is a
sibling of the dialog inside the same parent, so the corrected walk would have
marked *it* inert too. `inert` does not only remove an element from the
accessibility tree and the tab order — **it also removes it from hit-testing**.
An inert scrim silently stops receiving clicks, so click-outside-to-close
would have broken.

No test caught this and no test would have, because the Phase 2 harness drove
the dialogs by keyboard. It was caught by asking what `inert` actually does
before shipping the ancestor fix. Elements that are part of the overlay rather
than the page behind it are now marked `data-wg-overlay` and skipped.

The pairing is the point: the first bug was found by driving the thing, the
second by understanding the primitive being used. Neither method would have
found the other.

### D13 — StatusMarker makes shape structurally inescapable
*Phase 2.*

`ui/StatusMarker.svelte` has **no `colour` prop and no `shape` prop**. A call
site picks a `kind` from a closed union and the geometry, colour and default
label come with it, from a frozen map.

This is enforcement, not convention. A component that accepted `colour` would
eventually be handed one without a shape — not through carelessness but
because at 3am the fastest way to say "this row is bad" is to make it red.
Removing the prop removes the option. Adding a state means adding a row to the
map, which is the review point.

`label` is customisable, because timestamps belong in it ("Ended 12:04:31"),
but it cannot be blanked — every kind carries a default and the label always
renders as visible text. The text is the accessible name, so the shape is
`aria-hidden`.

**One addition to DESIGN.md's five-state matrix: `pending`** (diamond, amber).
Approvals and ticket requests are a real state in this product — `/status/requests`,
`/session-approvals`, `/ticket-requests` — and were not in the mockups.

**Third DESIGN.md divergence: `ended` is a hollow ring, not a filled circle.**
DESIGN.md draws `live` and `ended` as identical solid 6px circles, separated
only by colour and the pulse. Those are the two most common states in the
product and they appear in the same column on adjacent rows constantly, so the
geometry was carrying nothing precisely where it is needed most — which
defeats the system's own geometry+label+colour rule at its most load-bearing
point.

`ended` sharing the ring with `online` is safe: a session's state and a
target's health never appear in the same column.

### D14 — AsyncButton's state machine extracted verbatim
*Phase 2.*

Lifted into `ui/asyncAction.svelte.ts` unchanged: the 500ms delay before the
spinner appears, the 1000ms hold on done/failed, the re-entrancy guard, the
form-validation handshake, and the width **and** height pinning from pre-click
measurements. Only the chrome around it is new.

`common/AsyncButton.svelte` is untouched and keeps working; Phase 4 migrates
its call sites and can then collapse the two.

One addition: the state machine sets `wg-validated` alongside Bootstrap's
`was-validated` on the parent form, so a form built from either generation
styles correctly while the migration is in flight.

### D9 — IBM Plex Mono is the UI mono; Caskaydia Cove stays terminal-only
*Phase 1. Resolves Q2.*

**The deciding fact was not letterform harmony — it was that Caskaydia is not
actually free.**

`monospace-fallback` is applied in exactly one place in the codebase:
`WebSshTab.svelte`, the xterm.js font config. The `@font-face` declaration is
on the eager path (it lands in the shared `wrap` chunk's CSS, loaded by both
the admin and gateway entries), but a browser does not fetch a font file until
the family is matched to rendered text. So today those 218.8 KB of OTF are
downloaded **only when someone opens an in-browser SSH session** — never on any
admin screen, never on the portal.

Making Caskaydia the UI mono would move that download onto every route that
renders a hostname, IP or fingerprint, which after Phase 4 is nearly all of
them:

| | bytes over the wire, per route that renders mono |
|---|---:|
| Caskaydia Cove (2× OTF) | 218.8 KB raw → **132 KB gzipped** |
| IBM Plex Mono (1× woff2) | 14.4 KB raw → **14.4 KB** (woff2 is already compressed) |

Plex Mono is **roughly 9× cheaper** on every admin route. The framing in the
Phase 0.5 baseline — "+11 KB with Plex Mono vs −29 KB reusing Caskaydia" — was
measuring `dist/` totals, where Caskaydia counts as already-sunk. That is true
of the directory and false of what any given user downloads. Correcting it
reverses the conclusion.

The letterform comparison agreed independently. Rendered side by side at 13px
in a table row against Plex Sans (see `/styleguide`):

- Caskaydia sits visibly heavier at the same nominal 400 weight, so mono
  columns shout relative to the sans columns beside them — bad in a dense table
  where every column should read at one volume.
- Caskaydia is wider per character, costing horizontal room in exactly the
  columns that are already longest (fingerprints, session UUIDs).
- Plex Mono shares Plex Sans's skeleton, so a row reads as one line of text set
  in two faces rather than two competing families.
- Both disambiguate `0/O` and `1/l/I` well; neither wins on legibility alone.

Caskaydia stays exactly as it is — `monospace-fallback`, applied only by
xterm.js, carrying the Powerline glyphs that terminal sessions need.

### D1 — Frontmatter palette is authoritative, not the prose palette
*Phase 0.5. Deviation from DESIGN.md.*

[DESIGN.md](./DESIGN.md) carries two incompatible palettes: the YAML
frontmatter (Material 3 tonal) and the prose "System Palette" section. A count
of every hex literal across the 14 Stitch exports settles which one the
mockups were built on:

```
 39  #e0e3e8  frontmatter text        39  #a9c7ff  frontmatter primary
 39  #101418  frontmatter canvas      26  #ffb94e  frontmatter amber
 26  #69dc9d  frontmatter success     26  #31353a  frontmatter surface-variant
 17  #0b0f13  frontmatter lowest      16  #7ba7f0  prose primary  <- only prose survivor
```

**The frontmatter palette wins.** The prose colour values
(`#0F1317` / `#1A2028` / `#2A323C` / `#7BA7F0` / `#F0A830` / `#3FB57A` /
`#E05C5C` / `#E9EDF2` / `#A3AEBA` / `#6B7785`) are **not implemented** and
should be treated as superseded.

The prose section's **rules** are implemented as written, because they are
palette-independent:

- state is always geometry + label + colour, never colour alone
- `font-variant-numeric: tabular-nums` on all numeric readouts
- sentence case everywhere; **no all-caps**
- no drop shadows, no gradients, no glassmorphism — depth is tonal + 1px hairlines
- `0px` radius on tables, data rows and sunken code blocks
- 8px base grid, 4px sub-grid
- centre-ellipsis truncation for IDs, fingerprints and hashes

### D2 — Error re-hued to a true red; M3 pair structure kept
*Phase 0.5. Deviation from DESIGN.md frontmatter.*

M3's `error: #ffb4ab` is a salmon pink that reads as a warning tone, not a
danger tone, next to `#ffb94e` amber. Re-hued to a true red.

Measured against the substrates an error-coloured element can land on:

| | `#101418` canvas | `#1c2024` surface | `#31353a` highest |
|---|---:|---:|---:|
| `#FF6B6B` | 6.67 AA | 5.91 AA | **4.45 FAIL** |
| `#FF7B7B` | 7.37 AAA | 6.53 AA | 4.92 AA |
| amber `#ffb94e` | 10.84 AAA | 9.60 AAA | 7.23 AAA |
| success `#69dc9d` | 10.86 AAA | 9.62 AAA | 7.25 AAA |
| primary `#a9c7ff` | 10.83 AAA | 9.60 AAA | 7.23 AAA |

`#FF6B6B` clears AA on both substrates named in the brief. It falls to 4.45 on
`surface-container-highest` (`#31353a`) — the hover/selected row tone — which
is below the 4.5 needed for normal text. **Open question Q1.**

Container pair, unchanged from M3:

| token | value | check |
|---|---|---|
| `error` | `#FF6B6B` *(pending Q1)* | see above |
| `on-error` | `#4A0003` | 5.85 on `#FF6B6B` — AA. M3's `#690005` gives 4.72, also AA but thinner |
| `error-container` | `#93000a` | solid destructive fill |
| `on-error-container` | `#ffdad6` | 7.24 on `#93000a` — AAA |

**Solid destructive buttons get a 1px `error` border.** The `#93000a` fill is
1.98:1 against canvas, which fails WCAG 1.4.11 (3:1 for UI component
boundaries) — the button is nearly invisible as a shape. A 1px `error` hairline
raises the boundary to 6.67:1 and matches DESIGN.md's convention that every
button carries a 1px border.

Amber `#ffb94e` and success `#69dc9d` are unchanged.

### D3 — Light theme derived from M3 tonal ramps, provisional
*Phase 0.5.*

DESIGN.md specifies dark only. Light is derived in Phase 1 and marked
provisional. **Phase 4 is not gated on light-theme review; Phase 5 is.**

Screens must be theme-agnostic. If a screen needs a light-specific fix, that
is a bug in the token layer, not in the screen — record it here and fix the
tokens.

### D4 — Roles matrix renders the real authorisation model
*Phase 0.5. Deviation from the mockup.*

`warpgate_roles_access_matrix` draws four capability columns — Connect,
Record, Copy/Paste, File Transfer. No such model exists: `Role` is
`{id, name, description, is_default}` and role↔target is a plain many-to-many
join with no per-capability granularity.

Implemented as: **rows = targets, columns = roles, one two-state toggle per
cell.** Matrix layout preserved, capability columns removed. Unenforced
toggles in an access-control UI are worse than no toggles.

### D5 — Fonts: IBM Plex Sans + IBM Plex Mono, self-hosted
*Phase 0.5. Deviation from DESIGN.md typography block.*

DESIGN.md's `typography:` frontmatter specifies **JetBrains Mono** for
`code-md`/`code-sm`, and the mockups reference it 26 times. The prose hedges —
"JetBrains Mono / IBM Plex Mono". Implemented as **IBM Plex Mono**: one
type family instead of two, and it matches the brief's air-gap requirement
directly.

All faces self-hosted via `@fontsource`. **No runtime requests to Google Fonts
or any other origin** — Warpgate is deployed in air-gapped and DMZ networks and
must render offline. The Stitch exports' `fonts.googleapis.com` and
`cdn.tailwindcss.com` links are reference-only artifacts and are never carried
into the implementation.

The CaskaydiaCove OTFs stay: they are the `monospace-fallback` family and carry
the Powerline glyphs xterm.js renders in terminal sessions.

### D6 — Scope boundaries
*Phase 0.5.*

- **SSO** = the OIDC section of `/config/parameters`. Folded into the
  Parameters sub-phase, not a screen of its own.
- **LDAP servers** gets its own screen, derived from the Targets list pattern.
- **Known hosts** = the whole `/config/ssh` page (Warpgate's own keys *and*
  known hosts), not a fragment.
- **Cluster: dropped.** No route, no component, and no endpoint in either
  OpenAPI schema. `UserSessionSnapshot` carries `node_id`/`node_hostname` and
  `tests/test_cluster_failover.py` exists, so clustering is real in the
  backend — but surfacing it needs new API surface, which this redesign
  forbids.
- **Overview** stays early in Phase 4. It is a **new route** (admin `/` is
  currently a bare redirect to `/status/sessions`), composed from existing
  `/sessions`, `/logs` and `/login-protection/status` endpoints.
- **Logo / brand: out of scope**, pending a fork-vs-upstream decision.
  `warpgate_aperture_logo` is not implemented.

### D7 — API gaps: omit rather than fake
*Phase 0.5. Deviations from the mockups.*

**Rule: if a derived column survives, it is named after what was actually
measured.**

| Mockup column | Reality | Resolution |
|---|---|---|
| Login protection → *Attempts* | `BlockedIpInfo.block_count` is times-blocked, not failed attempts | **rename** → "Times blocked" |
| Tickets → *Uses* | only `uses_left` is stored; consumed count is not | **rename** → "N uses left", no progress bar |
| Targets → *TLS* | exists, but per-protocol inside the `TargetOptions` union — not a uniform column | **move** → target drawer, with protocol context |
| Tickets → *Created by* | `Ticket.username` is the subject, not the creator | **drop** |
| Audit log → *Decision* | `LogEntry` has no decision field | **drop** |
| Targets → *Health* | no health field, no probe endpoint | **drop** |
| Targets → *Last used* | not on `Target`; derivable only by scanning paginated `/sessions` | **drop** |
| Targets → *Sessions* (count) | same | **drop** |
| Target drawer → *Test connection* | no probe endpoint exists | **drop** |

### D8 — DESIGN.md relocated
*Phase 0.5.*

Moved `design/warpgate_mission_console/DESIGN.md` → `design/DESIGN.md`. The
now-empty `warpgate_mission_console/` directory was removed. The Stitch exports
keep their `design/<screen>/{code.html,screen.png}` layout.

---

## Open questions

### Q7 — Three Biome a11y rules disabled for all `.svelte` files
*Raised Phase 2. Broader than intended; flagged for review.*

`src/ui` implements raw ARIA patterns that three Biome rules mis-model:

| rule | why it is wrong here |
|---|---|
| `noNoninteractiveElementToInteractiveRole` | ARIA in HTML explicitly permits `role="grid"` on `<table>`, and `ui/Table` **is** an interactive grid — roving tabindex, Space to select, `aria-selected` per row. Dropping the role would make `aria-selected` invalid. |
| `noNoninteractiveTabindex` | The APG tabs pattern calls for a focusable tabpanel so a panel with no focusable content of its own stays reachable and scrollable by keyboard. |
| `noStaticElementInteractions` | `ui/Tooltip`'s wrapper is a positioning context around arbitrary children. ARIA has no role for "element that reveals a tooltip about its child", and inventing one would be worse for a screen reader than the lint it silences. |

**The scope is wider than it should be.** These are disabled for every
`.svelte` file rather than just `src/ui/**`, because:

1. Biome's HTML-comment suppressions **do not attach to Svelte template
   nodes** — a `<!-- biome-ignore -->` above an element is reported as
   `suppressions/unused` while the diagnostic still fires, so there is no
   per-site way to express these.
2. A scoped `"includes": ["src/ui/**"]` override **resets inherited formatter
   and linter settings** for matched files rather than merging with them —
   it reformatted 28 files to tabs and semicolons and re-enabled rules the
   top-level config turns off.

A fourth was added in Phase 3: **useKeyWithClickEvents**, the Biome twin of
the svelte-check rule already suppressed inline at the same site — the command
palette's listbox options, whose keyboard handling lives on the input because
the ARIA combobox pattern forbids focusable options.

Narrow these if a later Biome release fixes either limitation. Phase 5's
runtime axe-core audit covers all four and is the stronger check — nothing
here is exempt from it.

### Q8 — Switch vs checkbox behind a save bar
*Raised Phase 3 for Phase 4. Nothing changed yet.*

`ui/Toggle.svelte` is `role="switch"`, which announces "this is on now". That
is right for a setting applied immediately, and **wrong for one sitting behind
a save bar**, where the honest announcement is "this will be true when you
save" — a checkbox.

`/config/parameters` is the screen where this bites: it is a large form behind
`SectionedForm`/`autosave`, and most of its booleans are deferred, not live.
Decide per-control during the Parameters sub-phase; both primitives exist.

### Q5 — Third ink tier and the two border tiers diverge from DESIGN.md
*Raised Phase 1. Implemented as described; flagged for review.*

The live contrast audit on `/styleguide` caught two token-layer bugs before any
primitive was built. Both are places where DESIGN.md's stated values fail AA
and the implementation takes AA instead.

**1. `--wg-text-subtle` is not `--wg-outline`.** DESIGN.md has three ink tiers,
the third being "inactive timestamps, non-critical units, disabled actions,
protocol markers". Aliasing that to M3's `outline` — a *border* role — measured
3.92:1 dark and 4.25:1 light on the hover-row substrate, failing 1.4.3 for the
timestamps and protocol markers it renders. Disabled controls are exempt from
1.4.3; inactive timestamps are not. Given its own value per theme:

| | value | canvas | container | highest |
|---|---|---:|---:|---:|
| dark | `#9da0ac` | 7.10 AAA | 6.29 AA | 4.74 AA |
| light | `#60636d` | 5.71 AA | 5.15 AA | 4.64 AA |

**2. Borders split into two tiers.** `outline-variant` measures 1.98:1 dark and
1.62:1 light against the canvas — below even 1.4.11's 3:1. That is correct for
what M3 intends it to be (a decorative divider, which 1.4.11 exempts) and wrong
for what DESIGN.md's prose asks of it, which is the border of every input and
select. The split:

| token | value | role | vs canvas |
|---|---|---|---:|
| `--wg-border` | `outline-variant` | decorative dividers only — row rules, cell hairlines | 1.98 / 1.62 — exempt |
| `--wg-border-strong` | `outline` | interactive component boundaries — inputs, selects, buttons, focusable cards | 5.87 / 4.25 — passes 3:1 |

**The rule: if a border is the only thing telling an operator where a control
begins, it is `border-strong`.** This makes inputs read slightly louder than
the mockups draw them. Deliberate, and the alternative is failing AA on every
form in the product.

### Q6 — Light theme is unreviewed
*Raised Phase 1. Gates Phase 5, not Phase 4, per decision #2.*

The light palette is derived and passes AA across every role and substrate, but
no human has looked at it for taste. It is marked provisional in `tokens.css`.

Screens must stay theme-agnostic. **If a screen needs a light-specific fix, the
token layer is wrong — record it here rather than patching the screen.**

---

## Resolved

### Q1 — error hue ✅ `#FF7B7B`
*Raised Phase 0.5, resolved Phase 1.*

`#FF6B6B` measured 4.45:1 on `surface-container-highest`, under AA for normal
text. Resolved in favour of AA across the full ramp over a higher number on two
substrates: the failure case was a hovered table row, which is exactly when an
operator is targeting that row. `#FF7B7B` measures 7.37 / 6.53 / 4.92. See D2.

### Q2 — UI mono ✅ IBM Plex Mono
*Raised Phase 0.5, resolved Phase 1.* See D9.

### Q3 — branching ✅ stacked
*Raised Phase 0.5, resolved Phase 1.* Phase N branches off Phase N−1; see the
branching table at the top. The "independently revertable" requirement is met
by `VITE_NEW_UI`, not by git history — Phase 2 cannot exist without Phase 1.

### Q4 — tracking `.md` ✅ gitignore negation
*Raised Phase 0.5, resolved Phase 1.* `!design/**/*.md` added to `.gitignore`
rather than force-adding each file, since `-f` silently loses anything someone
forgets to force-add.

---

## Environment notes

Recorded because they cost time to diagnose and will recur on a fresh checkout.

### Windows: two failures that will cost you an afternoon

Both bite on a fresh checkout, and the second one in particular fails in a way
that looks like success.

**1. Oracle's `javapath` shim segfaults.**

`openapi-generator-cli` runs the generator through `java`. On this machine
`C:\Program Files\Common Files\Oracle\Java\javapath\java.exe` — a stub Oracle
installs onto `PATH` — crashes with exit `-1073741819` (`0xC0000005`, access
violation) and **prints nothing at all**. A real JDK is installed at
`C:\Program Files\Java\jdk-26.0.1` and works fine; the stub just shadows it.

The symptom is `npm ci` failing in postinstall with an `Error` whose message is
blank. Fix, in whatever shell you run npm from:

```bash
export JAVA_HOME="/c/Program Files/Java/jdk-26.0.1"
export PATH="$JAVA_HOME/bin:$(echo "$PATH" | tr ':' '\n' | grep -v 'Oracle/Java/javapath' | paste -sd:)"
```

openapi-generator 7.7.0 runs correctly under JDK 26.

**2. `openapi:client:*` needs a POSIX shell, and half-succeeds without one.**

This is the confusing one. The scripts end in:

```
… && npx tsc --target esnext --module esnext && rm -rf src tsconfig.json
```

`rm -rf` is not a cmd.exe command. So on Windows the generator **succeeds**,
`npm i` **succeeds**, `tsc` **succeeds** and emits `dist/` — and then the
script dies on the cleanup step with `'rm' is not recognized`, exits 1, and
leaves `src/` and `tsconfig.json` sitting in `api-client/`. You get a working
client and a failed command, which reads like a broken generator.

`npm run devbuild` fails the same way for the same reason — it opens with the
POSIX env-var prefix `NODE_ENV=development`.

Fix — point npm at Git Bash, then run the project's documented commands
unmodified:

```bash
export npm_config_script_shell="C:\\Users\\<you>\\AppData\\Local\\Programs\\Git\\usr\\bin\\bash.exe"
```

**3. Pipe your build commands through `set -o pipefail`.** `npm ci 2>&1 | tail`
reports tail's exit code, not npm's, so a failed install looks clean. This is
how failure 1 above was initially missed.

### `//` comments in `biome.json` silently disable it

Biome's config is **not** JSONC. A `//` line comment inside `biome.json` does
not raise an error — Biome falls back to its built-in defaults and formats
everything with **tabs, double quotes and semicolons**, against both
`.editorconfig` and the project's own `javascript.formatter` settings. A
`"//"` key *does* error loudly (`unknown key`), which makes the silent case
easy to walk into after ruling the loud one out.

Symptom: `biome format --write` reformats files to tabs and the diff looks
like the formatter changed its mind. Check `biome.json` for comments first.
This cost a 28-file reformat during Phase 2.

### `npm run lint` does not run Biome

`"lint": "npm run biome && svelte-check"` and `"biome": "biome"` — invoking
Biome with no arguments prints help and exits 0. So `npm run lint` only ever
runs `svelte-check`. The real Biome gate is CI's `biome ci`
(`.github/workflows/biome.yml`), which is not reproduced by any npm script.

Separately, `biome ci` reports thousands of findings against this checkout,
overwhelmingly in untouched code (`src/admin` 2447, `src/gateway` 958,
`src/common` 144) plus `dist/assets` 1290 when a build is present. Pre-existing;
not investigated further.

### Missing toolchain

- **cargo, just and docker are not installed here.** Phases 1–5 are node-only
  and unaffected. Phase 6 (release binary + `docker/local-testing`) is blocked
  until they are. `just openapi-all` is likewise unavailable — but a
  presentation-layer change should never need it, since regenerating schemas
  from Rust implies Rust changed.
- `just npm <args>` is a thin `cd warpgate-web && npm <args>` wrapper, so plain
  `npm` works identically while `just` is missing.

### Viewing the styleguide without a backend

`/styleguide` is registered in `gateway/Root.svelte` outside the auth gate, so
it renders against a static server — no running Warpgate needed:

```bash
npm run devbuild      # production build strips the route
# then serve warpgate-web/dist/ with /@warpgate/* mapped to dist/*
# and open  http://localhost:<port>/#/styleguide
```

### Two primitives the fork check found, not the design (screen 6c)

The mechanical fork check (grep the new-UI screens for repeated patterns before
each screen commit; two matches in different files = stop) earned its keep
twice in one commit.

**`ui/CopyButton.svelte`.** `common/CopyButton.svelte` is built on sveltestrap's
`Button` and `svelte-fa`, and **two already-written new-UI screens imported it** —
`CreateOtpModal` (landed in 6b) and the new `CertificateCredentialModal`. That
would have kept sveltestrap alive past the deletion commit, and it would have
surfaced as a build failure at the worst possible moment rather than here.

It keeps the `copy-text-to-clipboard` dependency deliberately.
`navigator.clipboard.writeText` only exists in a **secure context**, and this
admin UI is reachable over plain HTTP on internal addresses, where that API is
`undefined`. The package falls back to the `execCommand` textarea trick, which
works there. Swapping it for the modern API would break copying in exactly the
air-gapped and DMZ deployments this fork targets.

**`ui/Textarea.svelte`.** Byte-identical hand-rolled textarea CSS in
`kubernetes/Options.svelte` (screen 4f, already committed) and
`PublicKeyCredentialModal.svelte`, each with its own label-wrapper div. Same
shape of omission as Callout: the Phase 2 primitive set has no multi-line
field, so every screen that needs one invents it. The API mirrors `Input` field
for field so the two are interchangeable at a call site. `mono` defaults to
**on** — every multi-line field in Warpgate holds machine text (PEM, OpenSSH
keys, YAML) and proportional type makes those materially harder to proofread.

`ui/forms.css` came out of the same pass: three byte-identical `.fields` blocks
across the credential modals. Same consolidation as `markers.css`, layout only.

### `ui/Input` swallowed `data-autofocus`

`focusTrap` moves focus on open by `node.querySelector('[data-autofocus]')`,
which needs the attribute on a **real DOM element**. `ui/Input` had no such
prop, so `<Input data-autofocus />` was a type error in the four credential
modals — and in a plain `.svelte` file with looser typing it would have been
silently dropped onto nothing, leaving focus to fall back to the first tabbable
element with no visible symptom. Added an explicit `autofocus` prop that
forwards `data-autofocus` onto the `<input>`; `ui/Textarea` has the same.

### A local `confirm()` shadowed `window.confirm`

`ui/ConfirmDialog.svelte` named its own handler `confirm()`. Harmless at
runtime (it is a declaration, not an assignment, so Biome's `noGlobalAssign`
stays quiet) but it put the replacement for `window.confirm` into the grep that
audits for remaining `window.confirm` call sites. Renamed to `runConfirm`. Same
family as the earlier `open` / `status` / `close` shadowing.

### Biome's import sorter walks docblocks down the import list

A `/** ... */` block placed directly above the first `import` is treated as
that import's leading comment and **travels with it** when the sorter reorders.
The file-header docblocks in three files ended up parked in the middle of the
import list. Separating the docblock from the first import with a blank line
detaches it; verified stable across a second `biome check --fix` pass.

### The theme bundles are `.js`, not `.css`

`theme.dark` and `theme.light` are emitted as **JavaScript** chunks
(177.7 + 178.6 = 356.3 KB), not stylesheets — they are the Bootstrap SCSS
imported through JS. Any measurement that greps `dist/assets/*.css` for them
finds nothing and silently reports a 356 KB shortfall. This is the
reclassification the Bootstrap deletion is expected to realise: those bytes
move from the JS column to the CSS column rather than simply disappearing.

### Screen 8: what the Tickets mockup shows that the API does not have

The `Ticket` model is `id, userId, username, description, targetId, target,
usesLeft?, selfService, expiry?, created`. Measured against
`warpgate_access_tickets/screen.png`, these were omitted rather than faked:

- **Role column** — a ticket carries no role; access is granted via the target.
- **Created By column** — `username` is the ticket's *subject*, not its issuer.
  There is no issuer field at all. The column is relabelled "User", which is
  what the field actually means.
- **"1 of 3" uses** — only `usesLeft` is returned. The original `numberOfUses`
  is accepted on create and never read back, so the denominator does not exist.
  Shown as uses left alone.
- **Revoked status** — not a state. `deleteTicket` removes the row; there is no
  tombstone. The filter offers Active / Expiring / Used / Expired, all derived.
- **Historical quota, Velocity (24h)** — need deleted tickets and a time series.
- **Issuer filter, Export** — no backing field, no endpoint.
- **"Ticket Payload Scaffolding (Live Bastion Wire)"** with TOKEN_AUTH,
  FINGERPRINT and POLICY_EVAL lines — invented wholesale. No such API exists,
  and the values shown (a root CA signature, an IP-pinning bypass) describe
  features Warpgate does not have.

Ticket state is derived on load, once, into a Map keyed by id — not recomputed
per cell. Two `Date.now()` readings in one render pass can put a ticket in
"active" for the stat cards and "expiring" for the table row.

### A third sveltestrap component reaching into the new UI

`common/RelativeDate.svelte` wraps its text in sveltestrap's `Tooltip`, and
**Sessions and Session — screens 1 and 2, both committed — imported it**. After
`common/CopyButton.svelte` this is the second such find, which makes the
pattern worth stating: a shared component under `common/` is not automatically
safe for the new UI. Before the deletion commit, every `common/` import from
`admin/screens/` needs checking, not just the ones that look like widgets.

`ui/RelativeDate.svelte` drops the styled tooltip for a native `title`, which
is a deliberate divergence. ui/Tooltip reveals on hover *and* focus, but it
observes `focusin` from its children, and a `<time>` element is not focusable —
so the styled tooltip could never reach a keyboard user in a table cell.
Making every date focusable to fix that would put a tab stop on every date in
every table. `title` is announced as the accessible description, needs no JS,
and `datetime` carries the unambiguous machine value that neither the relative
text nor a locale string does.

### `ConnectionInstructions` is deferred to screen 13

529 lines, sveltestrap-based, and imported by six callers — including
`admin/screens/target-detail/Target.svelte`, which is already committed. It is
a screen-sized migration in its own right and it is most central to the portal,
so it moves at screen 13 rather than being absorbed piecemeal into screen 8.
Same treatment the credential modals got in 6c.

### The full `common/` blast radius for the Bootstrap deletion

`common/CopyButton` and `common/RelativeDate` were not isolated cases. A
complete audit of what migrated code imports from `common/`, separating
runtime imports from type-only ones (which Rollup erases and which therefore
cost nothing):

| Component | sveltestrap | Runtime call sites in migrated code |
|---|---|---|
| `Loadable` | yes | target-detail/Target, CredentialEditor, SsoCredentialModal, user-detail/User |
| `ItemList` | yes | Targets, **ui/Table** — deliberate, Table wraps it by design |
| `RateLimitInput` | yes | target-detail/Target, user-detail/User |
| `ConnectionInstructions` | yes | target-detail/Target, tickets/CreateTicket |
| `GettingStarted` | yes | Sessions |
| `CredentialUsedStateBadge` | yes | CredentialEditor |
| `CopyableTextArea` | yes | target-detail/ssh/KeyCheckerResult |

Type-only imports of `common/ItemList.svelte` (Sessions, Users, Tickets) pull
in nothing at runtime and are fine as they are.

`ui/SkeletonRow` mentions `DelayedSpinner` in a docblock but does not import
it; the primitive layer's only `common/` dependency is `ui/Table` → `ItemList`,
which is the approved arrangement.

So "the new UI has no sveltestrap" is true only of *direct* imports. Seven
shared components have to migrate before the deletion commit can build, and
they are not on the numbered screen list. `ConnectionInstructions` is booked
for screen 13; the rest need a home.

### "Remove the corpse" does not apply until both UIs stop referencing it

`common/StatCard.svelte` had exactly one importer, `admin/status/LoginProtection.svelte`,
which screen 9 replaces — so it looked dead and was deleted. It is not dead:
the **old** `App.svelte` still routes `/status/*` to `admin/status/Status.svelte`,
which still lazy-imports the old LoginProtection, which still imports
`common/StatCard`. Deleting it breaks the `VITE_NEW_UI=false` build, which is
the rollback path.

Caught by building the old UI, not by svelte-check — the old screen type-checks
fine right up until the import cannot resolve. Shared components can only be
removed in the deletion commit, once the old screens go with them. The
old-UI build is the test that proves it, and it stayed byte-identical
(1620.6 / 1264.3 / 356.3 / 36.4 / 2014.6 / 733.6) after restoring the file.

### In-place migration changes the OLD-UI bundle too

Screen 10 migrated `admin/log-viewer/LogViewer.svelte` and its badges **in
place**, because the sveltestrap surface was one Alert and two Tooltips inside
907 lines of virtualizer and pagination logic. Copying it would have duplicated
900 lines to restyle 30.

The consequence is that the old-UI build is no longer byte-identical to
baseline: the old `Log.svelte` and `admin/status/Session.svelte` render the
same migrated components, so `VITE_NEW_UI=false` now pulls in ui/Button,
ui/Callout, ui/Input, ui/Tooltip and ui/Badge.

  old-ui before  JS 1620.6 | CSS 36.4 | total 2014.6 | gz 733.6
  old-ui after   JS 1629.2 | CSS 45.1 | total 2031.8 | gz 737.8

This is fine, and it is worth being precise about why: `admin/index.ts` — the
shared entry carrying the `VITE_NEW_UI` test — imports `'../theme'`, so
`theme/tokens.css` is loaded under **both** flags. The migrated components
render with correct tokens in the old UI rather than unstyled. Verified in the
old-UI output: `LogViewer-*.css` contains both `--wg-*` token references and
the `wg-badge` / `wg-tip` classes.

So the rollback invariant changes from "old-UI build is byte-identical" to
"old-UI build still builds and still renders correctly". The first phrasing
only ever held while every migration was a copy. Any future in-place migration
moves the old-UI number, and the check that matters is the build plus a visual
pass, not the byte count.

### The portal had no rollback flag

`gateway/index.ts` mounted `Root.svelte` unconditionally — `VITE_NEW_UI`
existed only on the admin side. Migrating any portal screen in place would
have changed the live sign-in page with no way back, against the rule that the
flag *is* the rollback mechanism.

Screen 12 adds the same gate to the portal: `gateway/index.ts` chooses between
`Root.svelte` and `RootNew.svelte`, with the test written **inline** for the
same reason as the admin side — Rollup only eliminates the losing branch when
`import.meta.env.VITE_NEW_UI` is a literal in that module. Importing `NEW_UI`
from `flags.ts` ships both shells; that cost +111 KB when it happened in
Phase 1.

Verified by the two-build probe:

  VITE_NEW_UI=false   App- 6 chunks, Root- 2   AppNew 0, RootNew 0
  VITE_NEW_UI=true    App- 0 chunks, Root- 0   AppNew 6, RootNew 2

### `'\d{6,8}'` is not the pattern you think it is

The sign-in OTP field carries `pattern="\d{6,8}"` — 6 digits for TOTP, up to 8
for recovery codes. Writing that as a Svelte expression `pattern={'\d{6,8}'}`
produces the string `"d{6,8}"`, because `\d` is not a recognised JS string
escape and collapses to a bare `d`. The attribute then matches literal `d`
characters, so **every valid code is rejected** — and the source still reads
correctly at a glance.

Biome's `noUselessEscapeInString` caught it, which is worth noting because its
message ("the character doesn't need to be escaped") sounds cosmetic and is
not: the suggested fix is correct precisely because the escape was already
doing nothing.

The screen now uses `/\d{6,8}/.source`, a regex literal, which cannot go wrong
this way. Verified against the original's accept/reject set: 6, 7 and 8 digits
accepted; 5 digits, 9 digits and non-digits rejected — and confirmed that the
string-literal form rejected all three valid lengths.

The portal mockup's six separate digit boxes are omitted for the same reason
the pattern matters: the field has to accept 6 **to 8** characters, which a
fixed six-box control cannot express. A single field also pastes correctly
from a password manager.

### Screen 13: the portal target card has almost no data to put in it

`TargetSnapshot` — what the **portal** sees — is `id, name, description,
kind, externalHost?, group?, defaultDatabaseName?`. That is the whole model.

The mockup's cards show a hostname and port, a role list, and an
Online/Unreachable status, none of which exist here. The missing host and port
look like an oversight and are not: the portal deliberately does not publish
internal addresses to users, which is most of the point of a bastion. So the
card keeps the mockup's *shape* — roomier than an admin table, right for a
dozen items — with the fields that exist, and drops the rest along with
"11 operational / 1 degraded", the RECENTLY USED strip, the ZONE label and
the per-card copy button (whose only sensible payload is the address that
does not exist).

The protocol filter chips are kept: `kind` is real, and the chips are derived
from what the search returned rather than from what the chip filter then
narrows it to — otherwise choosing one chip makes the others disappear.

### Two accessibility defects found by migrating, not by auditing

**The certificate rows in ConnectionInstructions were fake buttons.** Each was
`<a href="#" onclick={e => { e.preventDefault(); select(...) }}>`. It announced
as a link, offered a meaningless open-in-new-tab, and gave no indication of
which certificate was selected — the selected state was a background colour
only. They are real `<button aria-pressed>` now.

**The portal's "open targets in a new tab" preference announced as nothing.**
It was a switch nested inside a sveltestrap `DropdownItem`, so it was neither
a menu item nor a checkbox to assistive tech, and the reason it was disabled
under administrator policy was carried by a hover-only tooltip. It is now a
`menuitemcheckbox` with `aria-checked`, and the policy reason is a visible
hint. `ui/Menu` grew checkable items for this, and a checkable item keeps the
menu open so the tick can be seen to change.

Biome's `useAriaPropsSupportedByRole` initially flagged `aria-checked` because
the `role` was a ternary it could not resolve statically. Splitting it into two
branches with literal roles fixed the warning and is clearer — each element is
now statically verifiable rather than only correct at runtime.

## The migration is complete

The redesigned UI is the only UI. `VITE_NEW_UI` is gone, both old shells are
deleted, and Bootstrap and sveltestrap are out of `package.json`.

### Final state

```
svelte-check   1081 files (was 1304), 0 errors, 0 warnings
ui/ primitives 26
.svelte files  147
routes         36 admin, 8 portal
native dialogs 0 window.confirm, 0 alert()
sveltestrap    0 imports anywhere in src/
```

Bundle, against the Phase 0.5 baseline:

```
baseline  JS 1620.6 | theme 356.3 | CSS  36.4 | total 2014.6 | gz 733.6
final     JS 1231.2 | theme   0.0 | CSS 118.6 | total 1707.3 | gz 703.2
                                                -15.3% raw, -4.2% gzipped
```

The 10% budget was a ceiling and the result comes in under the original. The
356 KB of compiled Bootstrap JS is gone outright, partly offset by +82 KB of
token CSS — the JS-to-CSS reclassification predicted in Phase 1, realised.

### Deleting the old UI was computed, not guessed

A reachability walk over static **and** lazy imports from the four real entry
points (admin, gateway, embed, styleguide) produced the delete list: 45 files
that nothing reaches. Four unreachable files were kept deliberately —
`vite-env.d.ts` and `gateway/zmodem.js.d.ts` are ambient type declarations that
no import mentions, and `ui/index.ts` / `shell/index.ts` are the primitive
barrels.

Doing this by inspection would have deleted at least two of those four.

### Two audit corrections worth remembering

**The first audit script under-reported by half.** It followed only top-level
`import` statements, and `AppNew` reaches every screen through
`asyncComponent: () => import(...)`. It cheerfully reported ZERO sveltestrap
reachable while 32 files were still live. Any reachability check on this
codebase has to follow dynamic imports.

**Seeding the audit with the entry points inflates it instead.** `admin/index.ts`
and `gateway/index.ts` referenced *both* shells while the flag existed — that
is what a flag is. Seeding them made the figure jump to 35. The meaningful
seeds were the two new shells plus `RootNew`.

Both mistakes were mine, in the same tool, in opposite directions.

### `sass` stays

Removed with Bootstrap, then put back. It is a build-time preprocessor, not a
UI framework, and 17 files still use `<style lang="scss">` for nesting. It never
reaches the browser. "Delete Bootstrap" and "delete the SCSS toolchain" are
different jobs and only the first one was asked for.

### A fresh clone cannot build without `just openapi`

The generated OpenAPI clients are gitignored and produced by `postinstall`,
which needs Java and a POSIX shell. A fresh clone therefore has no
`src/*/lib/api-client` until that runs — `npm ci` alone is not enough. The
Dockerfile already accounts for this; a human cloning the repo on Windows will
hit the `rm -rf` failure documented earlier unless `npm_config_script_shell`
points at Git Bash.

Verified by cloning to a clean directory at the flip commit: no old-UI file is
present, `package.json` has no Bootstrap or sveltestrap, and with the API
clients supplied the build produces byte-equivalent output (1705.7 KB against
1705.5 in the working tree).

### Route shadowing: `/config/targets/create` was parsed as a target id

Reported from a running instance:

```
ERROR HTTP: Request failed method=GET
  url=.../@warpgate/admin/api/targets/create
  error=ParsePathError { name: "param0",
    reason: "failed to parse \"string_uuid\": invalid character: found r at 1" }
```

Clicking **Add a target** produced a 500. The `r` at position 1 is the second
letter of `create`.

**Cause.** svelte-spa-router keeps routes in declaration order and returns the
FIRST pattern that matches. `AppNew.svelte` declared `/config/targets/:id` in a
"migrated" block at the top of the routes object while `/config/targets/create`
stayed in the "not yet migrated" block eleven entries below it. So `create`
matched `:id`, the target-detail screen mounted with `id = "create"`, and its
`getTarget({ id })` asked the server for a target whose UUID is the word
`create`.

This was mine, introduced when AppNew was written: splitting the table by
migration status separated a route family, and `create`/`:id` only work if they
stay adjacent and in that order. Every other family (users, access roles, admin
roles, target groups, LDAP) happened to keep both halves in the lower block and
was unaffected — which is why nothing else broke.

**Fix.** The migration-status split is gone (everything is migrated). Routes are
grouped by family, and within a family every literal path precedes any `:param`
path. The rule is stated in the file, with this failure as the example.

**Checks added to the scratchpad tooling** — worth re-running after any routing
change:

- *shadowing*: compile each route with `regexparam`, exactly as the router
  does, and report any literal route an earlier pattern already matches. It
  reproduced this bug and found no others; both portal tables were clean.
- *resolution*: assert that eleven representative paths reach the intended
  component, including every `…/create` in the app.
- *dangling links*: collect every `push`, `replace` and in-app `href`, and
  check each against the route tables. 51 distinct links, all resolve.

The route SET was diffed against the previous commit to confirm the regroup
added, removed and renamed nothing.

## Deleting Bootstrap left ~25 screens unstyled

Found while hunting for further runtime defects after the routing fix, by
asking a question the migration never asked: *which CSS classes does the markup
still use that nothing defines any more?*

The screens 15-23 sweep replaced sveltestrap **components**. It did not replace
Bootstrap **utility classes**, because nothing forced it to — `class="d-flex
mt-3"` compiles fine with no stylesheet behind it and fails silently in the
browser. Deleting Bootstrap also took `theme/_theme.scss`, which had imported
it and had itself defined `.container-max-md`, `.page-summary-bar` and
`.modal-button`.

**299 class usages across 25 files, 122 distinct classes.** The worst affected
were Parameters, TicketRequests, LdapServer, LdapUserBrowser, AdminRole,
AccessRole, ConnectionInstructions and SSHKeys — rendering with browser-default
inputs, no flex rows, no max width and unstyled buttons.

### The checker was wrong twice before it was right

The first version asked "is this class defined anywhere in `src/`?" That is the
wrong question. **A Svelte `<style>` block is scoped to its component**, so the
`.btn` rule in `PlayerToolbar.svelte` never reached the `.btn` in
`LdapServer.svelte`. Only three things are actually global: a plain `.css`
file, a rule inside `:global(...)`, and a `<style global>` block. Asking the
scoped question moved `btn` (11 files), `list-group-item` (6), `list-group` (5)
and `row` (3) from "fine" to "orphaned".

The second version over-reported, because a Svelte class attribute has four
shapes at once — `class="a b"`, `class={expr}`, `class="a {expr}"` and
`class:name={expr}` — and a naive regex turned `class={props.class ?? ''}` into
three "classes" named `{props.class`, `??` and `''}`. Names a template splices
into (`wg-marker-{shape}`) are not statically checkable at all and are now
dropped rather than reported.

Both mistakes were in my own tool, and in opposite directions — the same
failure as the sveltestrap reachability audit earlier. A checker that has not
been made to report a known-bad case is not evidence.

### The fix: `ui/compat.css`

One global stylesheet, imported from `theme/index.ts` (which both entry points
already import, so both bundles get it — verified in both built HTML files).

It is written **in terms of the design tokens**, not as a Bootstrap imitation.
`.btn.btn-primary` is the same object `ui/Button` draws; `.form-control` is the
same shell `ui/Input` draws. The consequence is that the affected screens look
like the redesign *now*, and converting their markup to the primitives later is
a cleanup with no visual change, rather than a second migration. The file is
meant to shrink to nothing and says so at the top.

Bootstrap's spacing steps land exactly on the token scale — 1=xs (0.25rem),
2=sm (0.5), 3=lg (1), 4=xl (1.5), 5=3xl (3) — so the rhythm the old markup was
laid out to is preserved rather than re-guessed.

Two deliberate judgements:

- **The spacing scale is generated in full**, not limited to the steps in use.
  Everything else in the file is strictly what the markup references. A missing
  `.mt-2` is invisible until someone opens that screen, and that asymmetry is
  worth ~1 KB.
- **`.form-switch` is redrawn as a toggle** rather than left as a checkbox, so
  the LDAP screen reads the way it did. The control stays a native checkbox
  underneath, so its keyboard and assistive-tech behaviour is unchanged, and
  the transition is disabled under `prefers-reduced-motion`.

Specificity is not a risk here: Svelte's scoped selectors compile to `(0,2,0)`
and these are `(0,1,0)`, so any component rule still wins. The generic names
(`.row`, `.table`, `.nav`) cannot reach a proxied HTTP target either — that is
a different document.

```
122 orphaned classes / 299 usages  ->  29 / 31
bundle  1707.3 -> 1719.1 raw (+11.8 KB), 703.2 -> 705.3 gz (+2.1 KB)
        still -14.7% raw / -3.9% gz against the 2014.6 / 733.6 baseline
```

### What the remaining 29 are

None are Bootstrap. They split three ways:

- **False positives** — string literals inside an expression that feed a
  dynamic name or are not classes at all: `diamond`, `dot`, `warning`
  (`wg-marker-{shape}`), `certificate`, `oidc` (a `kubeconfigMode` value),
  `kind`, `session`, `username`.
- **Hooks that need no rule** — a wrapper element whose children carry the
  styling, or a class passed to a child component so callers can target it:
  `wg-tabs`, `wg-skeleton`, `wg-check-label`, `wg-status-label`,
  `wg-table-search`, `wg-table-density`.
- **Genuinely missing rules, in my own new code** — `panel` (3 files),
  `head-actions`, `head-titles`, `notice`, `tl-field`, `help-text`, `hostkey`,
  `hostkey-lead`, `probe-label`, `sg-type`, `sg-spacing` and the four
  `a-callout-*`. Fixed separately; a compatibility stylesheet is the wrong
  place for them.

## …and sixteen dangling `var()` references, which a class checker cannot see

Found immediately after, while reading `HelpText.svelte` for an unrelated
reason. The orphaned-class audit asks about **classes**. Deleting Bootstrap
also removed its **custom properties**, and a dangling `var()` is invisible to
a class-based check, to the compiler, and to `svelte-check`.

CSS makes this worse than a missing class. An undefined custom property in a
`var()` with no fallback is **invalid at computed-value time**: the whole
declaration is discarded and the property resolves to inherit (inherited
properties) or initial (everything else). The failure is not "no style", it is
"a different style", and nothing reports it.

### Ten `--bs-*` references, in four files

| site | what it did |
|---|---|
| `StickyActionBar` | `background: var(--bs-body-bg)` → **transparent**. A sticky bar that content scrolls under had no background: page text showed through the save bar on Parameters. `border-top` was dropped entirely. |
| `LogViewer` header | `var(--bs-body-bg, #fff)` → the fallback fired, giving a **white bar in the dark theme**. Its separator was `rgba(0,0,0,.12)` — black on dark, invisible. |
| `LogViewer` auth-failed rows | Bootstrap's danger palette via fallback hex; now `--wg-error` / `--wg-error-container`, with `--wg-on-error-container` for the text so the pairing carries its own contrast. |
| `HelpText` | `color` → inherit, so help text rendered at full body colour; the `border-left` shorthand was dropped, leaving the `border-left-style: dotted` on the next line to draw a 3px rule in the current colour. |
| `DesktopRecordingPlayer` | `var(--bs-font-monospace, monospace)` — harmless, the fallback fired. |

Plus two dead `:global(.spinner-border)` rules. **sveltestrap's `Spinner`
emitted that class; `ui/Spinner` does not.** Replacing the component silently
un-centred both recording players' loading spinners, because the rule that
positioned them stopped matching. A real `.loading` element now carries the
same absolute centring.

### Six references to tokens that never existed

`--wg-text-headline-sm` (5 files) and `--wg-text-display-sm` (1) are mine, and
are defined nowhere. DESIGN.md's type scale has headline-lg, headline-lg-mobile
and headline-md, then goes to body — there is no headline-sm and no display
step at all.

Every site already carried a fallback, so every site already rendered the
fallback; the references were an elaborate way of writing it. **Adding the two
tokens would have been inventing a step the design system deliberately does not
have**, so they are collapsed to what they already rendered instead: no visual
change, six fewer phantom tokens. It is worth noting they were not even
consistent — four fell back to `headline-md`, one to `body-lg`, one to
`headline-lg`.

### The checker was wrong once more, in the same way

Its first run reported `--marker`, `--size` and `--wg-stat-ink` as broken. All
three are set from the markup, as `style="--size: {n}px"` or the
`style:--name={…}` directive, and all three work. Scanning only `<style>`
blocks for definitions is the same scoping mistake as before, one namespace
over. Fixed; the audit now reports **0 dangling `var()`**.

### Why this survived a migration, a deletion commit and a clean svelte-check

Removing a dependency breaks **references**, not **imports**, and references
live in four namespaces:

1. class names — `svelte-check` says nothing; caught by the scoped orphan audit
2. custom properties — silent, and *changes* style rather than removing it;
   now caught by the same tool
3. class names a deleted component used to *emit* — `.spinner-border`; silent,
   and only findable by reading the rules that target them
4. SCSS variables — the one that is safe: sass errors on an undefined `$var`,
   so a green build already proves there are none

Three of the four fail silently. Bundle unchanged at 1719.2 KB / 705.3 gz.

## The last of it: eleven classes in the new screens with no rule behind them

With Bootstrap's classes bridged and the dangling `var()`s gone, the audit was
left with 29 orphans, none of them Bootstrap's. Reading each one rather than
trusting the count split them three ways.

**Intentional hooks — no rule wanted.** A wrapper element whose children carry
the styling (`wg-tabs`, `wg-skeleton`, `wg-status-label`, `wg-check-label`), a
class passed to a child component so a caller can target it (`wg-table-search`,
`wg-table-density`), and — the one worth naming — `a-callout-info` and its
three siblings in the styleguide, which are **selectors the contrast audit
looks elements up by**. A class can be an address rather than a style.

**False positives.** String literals inside an expression that feed a spliced
name or are not classes at all: `diamond`, `dot`, `warning` (they become
`wg-marker-{shape}`), `certificate`, `oidc` (a `kubeconfigMode` value).

**Genuinely missing rules — eleven, all mine.** These render as bare markup:

- **`panel`, in three delete dialogs.** `<p class="panel">` carrying the
  consequence text, defined nowhere, in AccessRole, AdminRole and LdapServer.
  The fix is not a `.panel` rule in three files — that is the fork this repo
  keeps producing — but `ConfirmDialog` styling its own body, once. It now
  wraps `{@render children()}` in an element it owns and reaches the caller's
  paragraphs through `.wg-confirm-body :global(p)`, which is the only way:
  snippet content carries the **caller's** scope hash, not the component's.
  The three call sites drop the class entirely.
- **`hostkey` and `hostkey-lead`, in the SSH host-key prompt.** The one that
  matters. The dialog asks the user to compare a fingerprint out of band, and
  the key is a single unbroken base64 run — with no rule it overflowed the
  modal, so the thing being verified was partly off-screen. Now a sunken code
  block with `overflow-wrap: anywhere`.
- `head-actions` (Roles), `head-titles` (User, needs `min-width: 0` or a long
  username pushes the actions off the edge), `notice` (Parameters — which
  turned out to have **no `<style>` block at all**, which is why it resolved to
  nothing), `tl-field` (Session), `help-text` (HelpText hung its styling on the
  bare `small` element, leaving the class it names meaningless; the class now
  carries it).

### One more theme bug, from a different angle

Hardcoded black and white in CSS is wrong by construction — it can be right in
at most one of the two palettes. A sweep found 24 declarations, 23 of them
legitimate: the token layer itself, the players' and terminal's black chrome,
the modal scrim, `EmbeddedUI` (injected into third-party pages), and the QR
code's white ground, which is documented in place because a QR inverted by a
dark palette is unreadable to most scanners.

The 24th was `.log-row`'s `border-bottom: 1px solid rgba(0, 0, 0, 0.06)` —
6% black on a dark surface, i.e. no row separators in the audit log at all. The
same defect as the sticky header's, one rule below it, missed on the first pass
because I was grepping for `--bs-` rather than reading the block.

```
orphaned classes  29 -> 21, all 21 classified as hooks or false positives
bundle            1720.0 KB raw / 705.5 gz
```

## 37 form controls with no accessible name

The screens 15-23 sweep unwrapped sveltestrap's `<FormGroup floating>` into a
`<div class="wg-field-group">` holding a `<span class="wg-field-label">` and a
raw control. **A `<span>` is not a `<label>`.** It has no `for`, so nothing
ties the text to the control: a screen reader announced 31 unnamed edit fields
on the global parameters screen, and the text was not clickable. `svelte-check`
has nothing to say about this, and neither does Biome — the markup is valid,
it just does not mean anything.

### The fix is the element, not an id

The obvious repair — give every control an `id` and every label a `for` — means
inventing 31 unique ids and keeping them unique forever. The HTML spec provides
exactly this shape instead: **implicit labelling**, `<label>text <input></label>`,
where containment does what `for` would. So `.wg-field-group` becomes the
`<label>` and nothing else moves.

Its precondition is one labelable control per group, so that was checked before
anything was rewritten: 33 groups, 32 with exactly one control, one with none
(it held a `Textarea` component). Two already had a real `<label for=>` and
were left alone — one of those was **double-labelled**, an explicit
`<label for="banner">` beside a `Textarea` already rendering its own hidden
label, so the field's accessible name was the same words twice. The component
now owns its label and shows it.

### It was not only Parameters

Running the check across every `.svelte` file found the same defect in the
deny-request dialog and in three fields of the portal's ticket request form,
plus two controls that never had a label at all: the LDAP user search box and
the recording player's seek slider. Those two get `aria-label` rather than
visible text, which is the idiomatic naming route for a search field and a
slider and does not change the design.

Two of the ticket-request fields also hold their own validation message inside
the group. There the `<label>` wraps **only** the text and the control, because
wrapping the whole group would splice the error text into the field's
accessible name — the field would announce itself as "Duration" plus whatever
the last error said.

### What the checker actually asserts

It asserts the **new** thing: every native control has an accessible name by
one of the four routes the spec allows — wrapped in a `<label>`, an `id`
matched by some `<label for=>`, `aria-label`, or `aria-labelledby`.

It was wrong twice, in the by-now familiar way. It missed Svelte's `{id}`
attribute shorthand, which is how every `ui/` primitive passes its id, and
reported four of them as broken. And it read the docblocks: this repo's
comments describe markup — "ui/Select is a real `<select>` over strings" — so
prose about a control was being counted as a control. Comment bodies are now
blanked with spaces of the same length, which keeps the reported line numbers
true.

```
58 native controls checked, all named   (was 37 unnamed)
```

Behaviour is unchanged, and that is asserted rather than assumed: the set of
`bind:value`, `bind:checked`, `onchange`, `oninput` and `onclick` expressions
in all three rewritten files hashes identically to `HEAD`. Only wrapping
elements moved. Bundle 1720.3 KB raw / 705.5 gz.

## A lost behaviour hiding behind a dead branch

I had this noted as "pre-existing dead config" and was about to delete it. It
was not. It was a regression I introduced.

`gateway/AppNew.svelte` passes `'on:navigation'` through svelte-spa-router's
`props`, and `redirecting` is never true, so the portal's "Opening your
session" spinner is unreachable. The easy reading is that nothing ever
dispatched it. Checking the history instead of assuming:

```
6342fcb3  HTTP targets support (fixes #116)
    <TargetList on:navigation={() => redirecting = true} />
    function loadURL (url) { dispatch('navigation'); location.href = url }
```

Upstream dispatched it **immediately before `location.href = url`**, so the
portal replaced the target list with a spinner for the gap between the click
and the browser leaving — which on a slow HTTP target is long enough to look
like the click did nothing. `screens/Targets.svelte` replaced `TargetList` and
dispatches nothing, and in Svelte 5 `'on:navigation'` is not an event listener
at all, just a prop whose name contains a colon. Two independent breaks, so
nothing complained.

Reconnected as an ordinary callback prop, which is what `on:` meant in Svelte
4. It fires only on the `location.href` branch: the new-tab branch leaves this
page where it is, and a spinner over a list that is still usable would be a
lie.

**The lesson is about the word "dead".** A branch that cannot be reached is
either configuration nobody needs or a feature whose wire was cut, and the two
are indistinguishable from the current tree. `git log -S` on the dead symbol
is what tells them apart, and it costs one command. I nearly deleted a feature
to make an audit come out clean.

## `docker compose up`, and the last of the two-UI scaffolding

Two requests, one underlying cause: the Docker setup still described a world
with two frontends behind a flag, and none of its entry points was a bare
`docker compose up`.

### What was actually still "old UI"

`docker/docker-compose.yml` pulled `ghcr.io/warp-tech/warpgate` — **the
published upstream image, which contains the old UI**. So the most obvious
command in the repo, `docker compose -f docker/docker-compose.yml up`, ran
exactly the thing this fork replaced. That is the old UI component worth
removing; deleted, superseded by the root `compose.yaml`.

`VITE_NEW_UI` was worse than inert. `admin/index.ts` and `gateway/index.ts`
read no flag any more, so the ARG selected nothing — but its default was
`false`, which meant every image built without an explicit build arg was
stamped `org.warpgate.new-ui="false"` while containing the new UI. A label that
answers the question **wrongly** is worse than no label. Removed from the
Dockerfile along with the value-normalisation block, and from
`dev-entrypoint.sh`, where `ui-new` / `ui-old` collapse into one `ui` task
(both old names kept as aliases so existing notes still work).

`docker-compose.build.yml` existed only to layer a build onto the published
image and pick a UI. Both reasons are gone; deleted.

Four source docblocks still said "behind VITE_NEW_UI", and two of them were not
merely dated but false: `shell/AppShell.svelte` and `shell/index.ts` both
claimed the shell was "not wired into the app yet" while
`admin/AppNew.svelte:222` renders it around every admin route.

### One command

`compose.yaml` at the repository root, because that is where `docker compose`
looks with no `-f`. It builds from the working tree with `context: .`, which is
what `docker/Dockerfile` needs (`COPY . /opt/warpgate` plus `COPY .git/`) and
what `.github/workflows/docker.yml` already uses.

The interesting part is first-run setup. The image's ENTRYPOINT is `warpgate`
itself, so a compose `command:` can only pass it arguments — it cannot express
"set up first, but only once". Rather than add a wrapper script to the
production image, which upstream does not have and which would make this fork's
image differ from the published one, the entrypoint is overridden with a shell
that runs `unattended-setup` when `/data/warpgate.yaml` is absent and then
`exec warpgate run`.

**The admin password is generated, not defaulted.** A known password in a
compose file is fine right up until someone runs it on a reachable host, and
this is a gateway to other machines — so if `WARPGATE_ADMIN_PASSWORD` is unset,
24 random characters are drawn from `/dev/urandom` and printed once. Setting it
in `.env` still works; `.env` is already gitignored.

`WARPGATE_EXTERNAL_HOST` is exposed for the same reason the deployment at
10.13.14.56 would otherwise be subtly wrong: it is baked into the URLs Warpgate
generates for HTTP targets and tickets, so a gateway set up as `localhost` and
reached at an IP hands out links pointing back at the visitor's own machine.

### The `$$` that had to be checked rather than assumed

Compose interpolates `$VAR` before the container sees it, so the entrypoint
script escapes every shell variable as `$$VAR`. `docker compose config` prints
those back as `$$` too, which proves nothing either way — its output is meant
to be re-consumable, so a literal `$` must be re-escaped on the way out.

Settled with a two-line throwaway compose file: `$HOME` rendered as
`C:\Users\AA3777371` (substituted by Compose), `$$HOME` rendered as `$$HOME`
(preserved as an escape). So the container receives a literal `$`, which is
what the script needs.

## A sign-in page that loads and then does nothing

Reported as "application is running but I can't open it on browser", with this
repeating in the server log:

```
WARN HTTP: Request failed method=GET
  url=https://10.13.14.56:8888/@warpgate/api/auth/state status=404
```

**The 404 is not the fault.** `Login.svelte` documents it: a 404 on
`/auth/state` means no auth flow has been started, which is what a fresh visit
looks like. Warpgate logs every 404 as a WARN, so the normal case looks like a
failure in the log. What the line does prove is that the browser reached the
server and the frontend executed — so whatever is wrong is after load.

### The cause was my compose default

`external_host` decides the session cookie's `Domain` attribute:

```rust
let domain = format!(".{host}");   // warpgate-protocol-http/src/lib.rs
```

My `compose.yaml` defaulted `WARPGATE_EXTERNAL_HOST` to `localhost`, so setup
wrote `external_host: localhost` and the gateway issued cookies for
`.localhost`. Reached at `10.13.14.56`, the browser discards them: every
request is anonymous, `/auth/state` 404s forever because no session identifies
an auth flow, and a correct password returns you to the sign-in page. My own
local run logged the giveaway and I read past it:

```
Cookie domain configured: .localhost (base host: localhost)
```

Unset, warpgate scopes cookies to whatever host the request arrived on, which
is correct at localhost, at a hostname and at an IP alike. So the variable is
**opt-in now**, and the container states which mode it is in on first run.
Verified both branches in a container with the binary stubbed: unset omits
`--external-host` entirely, set appends it.

`external_host` is still needed for HTTP target URLs, so the docs say to set it
*and* that it must match what users type — rather than presenting it as a
harmless nicety.

### A real defect found while chasing it

`Login.svelte`'s `init()` did not do what its own docblock said:

```
* init():  getDefaultAuthState; a 404 means NotStarted; anything else
*          rethrows rather than being swallowed into a blank form.
```

```js
if (err instanceof ResponseError) {
    if (err.response.status === 404) { authState = NotStarted }
    // no else — a 500 falls through both branches
} else { throw err }
```

A non-404 `ResponseError` was swallowed. `authState` stayed `undefined`, and
because `atStart` is derived from three concrete states, undefined makes it
false — hiding the password form, the SSO section and the cancel button. The
screen renders the heading "Continue signing in" over nothing. **A server-side
fault on `/auth/state` produced a sign-in page with no way to sign in and no
error saying why.** Now anything that is not a 404 rethrows into `Loadable`,
which shows what happened.

### What to check when a page loads but does nothing

In order of how often it is the answer:

1. `external_host` versus the address in the address bar — a mismatch drops
   every session cookie and nothing in the UI says so.
2. A 404 in the log that the frontend treats as a normal state.
3. An error swallowed by a `catch` that handles one status and forgets the
   rest — the shape above, now swept for across the codebase.

## `docker compose run warpgate setup` ran the gateway instead

Reported from the server: setup was invoked, and the log answered "Warpgate is
now running", binding listeners. The argument vanished.

Overriding `entrypoint` with `["/bin/sh", "-c", SCRIPT]` means Docker appends
the command to that array — and for `sh -c SCRIPT arg…`, **the first trailing
argument binds to `$0`, not `$1`**. So `setup` became `$0`, `"$#"` stayed 0,
the script never saw it, and fell through to its own `exec warpgate run`. Every
subcommand the image supports — `setup`, `check`, `recover-access`,
`client-keys` — was swallowed identically. The entrypoint override had quietly
removed a whole interface.

Two changes: a `warpgate-entrypoint` placeholder as the last entrypoint element
to absorb `$0`, so real arguments start at `$1`; and an explicit passthrough,
placed after the `/data` writability guard so `run warpgate check` still gets
the clear message when the mount is wrong, but before the bootstrap:

```sh
if [ "$#" -gt 0 ]; then
    exec warpgate "$@"
fi
```

Verified in a container with the binary stubbed: no args bootstraps then runs;
`setup`, `check` and `recover-access` each exec through untouched. And the
broken shape was re-run without the placeholder to confirm it reproduces —
`setup` ignored, gateway started — so the placeholder is demonstrably what
fixes it rather than a change that merely coincides with working.

**The `ExternalHostUnknown` warning in that same log is the fix from the
previous commit working.** "Cookies will be scoped to request host" is the
correct mode for a gateway reached by IP; it is a warning only because the
usual deployment has a hostname.

## The black screen: the app was mounting into a hidden div

The bug behind every "it runs but I can't open it" report, and it was mine.

Both `index.html` files hide the mount point deliberately, so the page cannot
flash unstyled markup before the stylesheet arrives:

```html
<style> #app { display: none; } </style>
<div id="app"></div>
```

`theme/_theme.scss` was what revealed it again:

```scss
#app { display: block; -webkit-font-smoothing: antialiased; }
```

That file was deleted with Bootstrap in `e0135fd3` and **nothing replaced the
rule**. Since that commit both entry points have mounted the application into a
permanently hidden div. Everything worked — the router ran, `/api/info`
resolved, `requireLogin` redirected to `/login`, every component mounted, the
`/auth/state` call went out — and none of it was visible. The screen was black
rather than white only because `:root` already sets `color-scheme: dark`, so
the user agent painted its own dark default with no author background over it.

Deleting Bootstrap also removed its Reboot, which was the rest of the base
layer. The redesigned screens were written while Reboot was still in place and
depend on it without saying so — `box-sizing: border-box` above all, without
which every `width: 100%` control with padding overflows its container. The
base layer in `tokens.css` now carries the minimum they actually need: the
`#app` reveal, border-box, and `body` margin/background/colour/font.

### Why nothing caught it

- `svelte-check` does not read CSS.
- Biome parses CSS but has no opinion about whether an element is visible.
- The build succeeds either way — there is nothing to fail.
- **The orphan-class audit only ever looked at class selectors.** `#app` is an
  id, so the one tool built specifically to find "markup that lost its CSS"
  had a blind spot shaped exactly like this bug.

That is the fifth blind spot found in my own tooling on this project, and the
only one that cost the user a working application.

### The guard

`basecheck.mjs` asserts the end state against the BUILT output rather than the
source: for every entry HTML, if it hides `#app`, then some stylesheet it links
must reveal it, and that link must come after the inline rule — the two
selectors have identical specificity, so order is the whole argument.

It was proved by reproduction, not by passing: the reveal was removed, the app
rebuilt, and the guard reported both pages BLACK and exited 1. Restored, it
reports both revealed.

## props_invalid_value: the target detail screen died before rendering

```
Uncaught Error: https://svelte.dev/e/props_invalid_value
    at O (Input.svelte)
    at Te (Options.svelte)
    at s (Target.svelte)
```

Svelte 5 refuses `bind:x={expr}` when `expr` is undefined **and** the child
declares `x = $bindable(<fallback>)` — a fallback would silently diverge from
the parent's state, so it throws instead. `ui/Input` and `ui/Textarea` both
declared `value = $bindable('')`.

Their call sites bind straight into API objects, and those fields are genuinely
optional. Confirmed in the generated models rather than assumed:

```
TargetRdpOptions.domain?: string
TargetHTTPOptions.externalHost?: string
```

So an RDP target saved with no domain, or an HTTP target with no external host,
threw on mount — before the screen rendered anything. That is the "stuck in
loading" state: `Loadable` never resolves because the child blew up building
its own subtree.

`bind:` needs an lvalue, so `?? ''` is not available at the call site. The fix
is in the primitives: drop the fallback. Safe, because neither component reads
`value` for anything but the native binding, and Svelte's `set_value` does
`element.value = value ?? ''`.

### The guard, and what it deliberately still reports

`bindcheck.mjs` maps every component's `$bindable(<fallback>)` props, then
finds `bind:` sites whose expression reaches INTO an object — `options.domain`
rather than a local variable the component owns. Local state is never
undefined; API fields are.

It reports 27 remaining, all `Checkbox`/`Toggle` bound to booleans. **Those are
not bugs**, and the models were checked one by one rather than mass-edited:
`allowInsecureAlgos`, `interactiveLogon`, `verifyTls`, `pathStyle`, `verify`
and the parameter flags are all `boolean`, not `boolean?`, on the READ models
the screens load. Only `ParameterUpdate` makes them optional, and nothing binds
to that. The count is left non-zero on purpose — it is the honest answer to
"what could throw if these ever became optional", and silencing it would throw
away the only warning that exists when an API field later gains a `?`.

## Sparse-data pass: three screens that only knew how to be populated

First review against a running instance with real but minimal data. Three
reports, one root cause: every screen was designed and reviewed against a
populated mockup, so n=1 was never drawn.

### What the brief asked for that already existed

The matrix brief asked for a sticky header row, a sticky first column and an
`overflow-x` container as though they were missing. All three were already
there — `.matrix thead th`, `.corner`/`.target-col`, `.matrix-scroll`. Written
from a screenshot, which is the right way to report a bug and the wrong way to
specify a fix. Checked before building, so the work went into what was actually
absent.

### 1. Roles matrix

The sparse case was not the table, it was the box around it. `.matrix-scroll`
is a block element, so it stretched to the full content width while the table
inside stayed one column wide: a page-wide bordered rectangle containing a
single checkbox. `width: fit-content` with `max-width: 100%` makes the border
hug the content and still lets the dense case scroll.

Added: a role filter — only targets could be filtered, and at twenty roles by
forty targets the harder axis was the unsearchable one; a line naming the
sparse case in numbers; and a 12rem ceiling with ellipsis on role columns,
because real role names are not "admin" and eight of them at natural width push
the checkboxes past the viewport.

The explanatory copy is byte-identical to HEAD, and so is the access logic —
both asserted rather than claimed.

### 2. Portal target list

The orphaned "Ungrouped" header was fixed in `ItemList`, not in the screen.
Suppressing it in the consumer's `groupHeader` snippet would have left
`GroupControls.available` still true, so "collapse all" would have hidden the
only card behind a header that is no longer drawn — a trap rather than a fix.
`buildRows` now returns the ungrouped shape when there is one distinct key,
which drops the header and empties `keys`, and `available` follows.

The grid is `repeat(auto-fill, minmax(16rem, 1fr))`, which lays out a full
row's worth of tracks whatever the content — so one card sat in the left track
with three empty ones beside it. Below four cards it switches to `auto-fit`
with a 20rem cap, so the row is full at one, two or three.

### 3. Username menu

Was a bare link to the portal profile: no affordance, no destination, and a
landing page with no sidebar. Now an account menu with a chevron trigger —
Profile, API tokens, Credentials, then sign-out — so each destination is named
before it is chosen and the profile page stops being a hub to pass through.

`ui/Menu` only drew the kebab used for overflow. A kebab beside a word reads as
actions ON that word, so the trigger gained a `chevron` variant.

The brief asked for a breadcrumb on the destination. It is not needed and was
not added: the portal header persists across `/profile`, carrying both a logo
linking home and — for admins — an Admin link back to the other shell. Checked
in `gateway/AppNew.svelte` rather than assumed.

### The standing gap

All three came from reviewing against populated mockups. Worth adopting the
brief's recommendation: once a seed script exists, walk every migrated screen
at zero, one and realistic volumes. Zero is covered by the Phase 2 empty
states. One is the gap.

## Upstream v0.29.1, three screens, and the compose rename

### The sync took a feature this fork cannot yet draw

Upstream #2185 adds Vault / OpenBao secret references — a target password or an
SSH client key can be `secret://backend/path#key`, resolved at use time. The
backend merged intact; its three UI components are sveltestrap and did not.
Recorded as UPSTREAM-ISSUES #9 with the exact cost and the route back in.

The deciding factor was not the line count. It is credential-handling code,
the generated admin client could not be regenerated on this machine — no Java
for `openapi-generator-cli`, no Rust for the schema step — so none of a port
could have been type-checked. A half-ported credential path is worse than an
absent one.

Worth noting for future syncs: the generated clients are gitignored and rebuilt
by `just openapi` during the Docker build, so a stale local client never ships.
It only blocks local verification, which is exactly what it did here.

### The roles matrix: two opposite bug reports

The sparse-data pass made the scroll container hug its table, because one role
and one target had drawn a page-wide bordered box around a single checkbox.
This pass asked for the opposite — that the table span the container, because
four roles bunched into 6rem columns against the left edge of an empty page.

Both reports are correct. They are different data volumes, so they get
different rules rather than one compromise that suits neither: the table is
`width: 100%` and the target column takes a 28% share, except when the existing
`sparse` flag is set, where the container hugs as before. Swapping one rule for
the other would have moved the bug rather than fixed it.

### Approval requests: the alignment was a structural difference

Approve and Reject did not line up between the two kinds of request because
the branches were not the same shape — a session wrapped its buttons in an
extra flex div, a ticket used `ms-auto` — and both leaned on the Bootstrap
compat bridge. Now one `icon | body | actions` grid serves both.

`min-width: 0` on the body is the load-bearing line: a grid item defaults to
min-content width, so without it a long target name refuses to shrink and
shoves the buttons off the right edge instead of ellipsing.

### compose.yaml -> docker-compose.yml

Renamed as asked. `docker compose up` is unaffected: Compose auto-discovers
`compose.yaml`, `compose.yml`, `docker-compose.yaml` and `docker-compose.yml`
alike, and `docker compose config` was run afterwards to confirm it still
resolves with no `-f`.

References updated in `.env.example`, `docker/Dockerfile` and
`docker/docker-compose.dev.yml`. `docker/local-testing/README.md` also says
"docker-compose.yml" but means its own file in that folder, so it was left
alone. The entries above in this log still say `compose.yaml` where they
describe what was done at the time, which is what a decision log is for.

## The stale-client blind spot, caught the expensive way

The merge commit warned that the generated API clients could not be
regenerated on this machine and so nothing could be type-checked locally. That
warning came true four minutes into a Docker build:

```
src/admin/config/SSHKeys.svelte:67
Error: 'importSSHClientKeyRequest' does not exist in type 'ImportSshOwnKeyRequest'.
       Did you mean to write 'importSshClientKeyRequest'?
```

Upstream v0.29.1 renamed one schema component, `ImportSSHClientKeyRequest` ->
`ImportSshClientKeyRequest`. The local generated client still had the old name,
so `svelte-check` passed here against types that no longer describe the API.

**The schemas are committed even though the clients are not**, so the drift was
always detectable without running the generator. Comparing the pre-merge and
post-merge schemas found exactly one rename and zero operationId changes, and
`GenerateSSHClientKeyRequest` and `UpdateSSHClientKeyRequest` were confirmed
still present — so it was one line, not a family of them. Worth doing before
the fix rather than after: each Docker round-trip to that error is four
minutes.

### schemacheck.mjs

Derives, from the committed schemas, the two name families the generator
produces — camelCased operationIds and camelCased component names — and checks
every `api.x()` call and every `xRequest:` key in `src/` against them. A
near-miss that differs only by case is reported with the correct spelling,
which is exactly the shape this bug had.

Proved by reproduction: with the old name restored it reports
`SSHKeys.svelte:67 importSSHClientKeyRequest: should be
importSshClientKeyRequest:` and exits 1; with the fix it reports no drift.

### The local checks now disagree, and that is correct

`svelte-check` reports 1 error against the stale client; `schemacheck` reports
none against the committed schema. **The schema is the authority** — Docker
regenerates from it, so the Docker build is the one that matters, and it will
now pass where it previously failed.

Until the client is regenerated, treat `svelte-check`'s baseline on this branch
as "1 known error at SSHKeys.svelte:67", not zero, and re-baseline after any
regeneration. The honest reading of a local green tick here is "nothing new
broke", not "the API contract holds" — that second question is schemacheck's.

## Upstream v0.30.0, and mstsc's "protocol error" 0xd06

### The sync

Upstream `warp-tech/warpgate` `main` at `5d4d8da6`, the commit that sets the
version to v0.30.0, merged into `new-design-full` as `2d7df158`: a merge commit,
no rebase, no force-push, nothing pushed. Upstream has not tagged it yet (the
newest tag is `v0.30.0-beta.3`), so builds report `v0.30.0-beta.3-N-g<hash>`.
The branches had diverged from `df67939f` by 59 fork commits and 108 upstream
ones. Outside `warpgate-web` the merge result is byte-identical to upstream
except for this fork's own Docker and documentation files.

Conflict resolution kept the redesigned UI and re-applied upstream's behaviour
on it; the merge commit lists what that meant screen by screen. Three things
found afterwards are worth knowing for the next sync:

- **Git spliced a sveltestrap toolbar into WebSsh without a conflict.** Both
  sides restructured adjacent lines, so upstream's `<Dropdown>` toolbar landed
  outside the conflict hunk, in front of this fork's toolbar. The only symptom
  was an "unexpected block closing tag" from `svelte-check`. After resolving,
  grep the merged Svelte files for components this fork removed (`Dropdown`,
  `ModalBody`, `color=`) — a clean merge is not a correct one.
- **Upstream components still lean on Bootstrap variables.** VirtualList (#2650)
  sets `border-width: 0 0 var(--bs-list-group-border-width)`, which nothing
  defines here; an undefined `var()` voids the declaration and the border falls
  back to `medium`. `ui/compat.css` maps the variable and restores row
  separators that VirtualList's wrapper divs would otherwise strip. Unused by
  any screen today, but `ItemList` exposes `virtual`, so it would have bitten.
- **#2734 added an SSH auth method the redesign could not show.** A target set
  up for Vault-signed certificates rendered an empty "Authenticate using"
  select. The setting was preserved on save (Svelte keeps a bound value no
  option matches), but an empty select reads as "nothing configured". It now
  names the method; the editor stays with the Vault UI (UPSTREAM-ISSUES #9).

Not integrated, by decision: the Vault secret-backend screens, now including
#2734's certificate editor. Merged but not adopted: VirtualList (#2650) is
available through `ItemList`'s `virtual`, but upstream enables it on lists this
fork draws as tables and card grids, which it cannot window, so long target
and user lists still render every row, as they did before. Not applicable:
#2669 defers loading a target's roles until the target is loaded, and this
fork's target screen already only asks for them after that.

### Distroless broke the compose bootstrap

The runtime image is Distroless since #2705: no shell, so the entrypoint script
that generated and printed an admin password is gone. First-run setup is a
one-shot `setup` service running `unattended-setup --if-config-exists=skip`,
which the gateway waits for, and `WARPGATE_ADMIN_PASSWORD` is required on the
first run. `WARPGATE_EXTERNAL_HOST` is gone with the script; `external_host` is
set in `data/warpgate.yaml`.

Getting the password into setup exposed an upstream bug: an EMPTY
`WARPGATE_ADMIN_PASSWORD` was accepted, creating an admin with no password —
and Compose produces an empty one from `${VAR:-}` or an unfilled `.env` line.
Setup now treats an empty value as absent (UPSTREAM-ISSUES #11), and the
compose file passes the variable by name, so an unset one stays unset.

### 0xd06: the denial was malformed, then thrown away

Full write-up in UPSTREAM-ISSUES #10. In short, a rejected native sign-in failed
twice over:

1. `ironrdp-server`'s `send_access_denied` (upstream IronRDP 0.13.0 code) sent
   the Set Error Info PDU as its bare 4-byte payload, without the Share Control
   and Share Data headers. No client can parse that; mstsc calls it a protocol
   error. Fixed in the vendored crate (`PATCHES.md`), which now also ends with
   a Disconnect Provider Ultimatum.
2. Warpgate's relay between the viewer socket and the RDP server's duplex was a
   `select!` branch that lost to the control loop or the server's result, both
   of which end at the same moment on a rejection, and `copy_bidirectional`
   failed on viewer input after the server ended. Either way the denial was
   dropped. `relay` and `drive_session` in `server/mod.rs` now deliver
   everything the server wrote and close without a reset.

The evidence, in the order it was gathered: the code (the bytes `07 00 00 00`
against MS-RDPBCGR 2.2.5.1.1); IronRDP's own client decoder rejecting those
bytes; pristine `ironrdp-server` 0.13.0 containing the same code, so it is not
a Warpgate patch gone wrong; and `tests/rdp_client.py`, whose authors had
already observed that "FreeRDP then only reports a transport error" on
rejection. The `0x…06` family of the code fits a failure in mstsc's security
layer, which is where a payload whose first word reads as security flags
(`0x0007`) would fail — consistent, but the code itself is undocumented.

Each regression test was shown to fail on the old behaviour before it was
trusted: with the upstream encoding put back, four denial tests fail; with
`copy_bidirectional` put back, a viewer that keeps typing receives nothing;
with the old `select!`, it receives one byte. One test needed tightening to be
a reliable witness: `select!` polls ready branches in random order, so with a
64-byte pipe the old code could still deliver the whole denial whenever the
relay happened to be polled first. A one-byte pipe makes it fail every time.

### Validation, and how it was possible here

This machine cannot link Rust (no MSVC build tools or Windows SDK) and its Java
segfaults, so neither `cargo` nor the OpenAPI generator runs natively. Both run
in containers instead, against a read-only mount of the working tree and from a
copy of the tracked files, so nothing in the tree can be modified:

- Rust in `rust:1.97.1-bookworm`, the Dockerfile's build image, with the pinned
  nightly from `rust-toolchain.toml`.
- The frontend in `node:24-bookworm` with a JRE, where `npm ci` regenerates both
  API clients from the committed schemas, as the Docker build does.

The vendored crate cannot be tested from the workspace — Cargo refuses a
non-member with dev-dependencies — so it is tested standalone from a copy,
the way IronRDP tests it.

| Check | Result |
|---|---|
| `ironrdp-server` unit tests, standalone | 16 passed (6 new) |
| `warpgate-protocol-rdp` unit tests | 39 passed (6 new) |
| `warpgate` setup tests | 7 passed (all new) |
| Reproductions: old encoding / `copy_bidirectional` / old `select!` | 4 / 1 / 1 tests fail, as intended |
| `cargo test --workspace --all-features` | 555 passed, 0 failed (58 suites) |
| Migrations through m00092 on seeded SQLite schemas | pass (the m00075/m00080–82 tests run the full chain) |
| `cargo fmt --check` on the changed crates | clean |
| `cargo cranky --workspace --all-features`, as CI runs it | 0 errors; none of its warnings are in the changed code |
| `cargo deny check` | advisories, bans, licenses, sources ok |
| `svelte-check` against freshly generated clients | 0 errors, 0 warnings, 1,112 files |
| Biome, `src/` | clean apart from one older warning in the styleguide's AuditTable |
| `vite build` | ok, 713.3 KB gzipped against the 733.6 KB baseline |
| Release image, built from a clean clone of `492094ed` with `release-no-lto` as compose does | builds; its own frontend step finds 0 errors, 0 warnings; the binary runs on the Distroless base (`warpgate version`) |

The application itself was not started, as asked: the Python e2e suite and an
mstsc session need a running gateway.

### Deploying

Rebuild the image on the server: `docker compose up -d --build`. No
configuration changes are needed for the RDP fix. On first deployment of this
version with an existing `./data`, setup skips and `WARPGATE_ADMIN_PASSWORD` is
not read.

To confirm the fix with mstsc, connect with a deliberately wrong password.
Expected: mstsc reports that the server denied the connection (its message for
`ERRINFO_SERVER_DENIED_CONNECTION`) instead of "protocol error 0xd06", and the
gateway logs `Authentication failed` and `Credential validation rejected`. Then
connect with the username in `user:target` form and the right password, which
should behave exactly as before. That mstsc session is the one check this work
could not run.

If you run Warpgate as a cluster: v0.30.0 replaces the shared cluster token
with mutual TLS between nodes (#2698), and migration `m00091` drops the old
token. Read upstream's cluster notes before upgrading clustered nodes. A single
gateway is unaffected.

## Upstream main 7ebeb145: v0.30.3, the v0.30.4 fixes, and two weeks more

### What was merged, and why main

Upstream published v0.30.0–v0.30.3 from `main`, then cut v0.30.4 from a new
`v0.30` maintenance branch. That tag is only a version bump on top of `main` at
`fe73525a`: its five security fixes are all on `main`. So `main` at `7ebeb145`
(2026-11-16) is a superset of the latest stable release, plus Azure Blob
recordings and other work, and is what was merged. One side effect: `main`'s
crates still say 0.30.3.

The branches had diverged from `5d4d8da6` by 67 fork commits and 107 upstream
ones. The merge is **staged, not committed**, as asked; the prepared message is
in `.git/MERGE_MSG`, so a plain `git commit` concludes it.

### The new navigation, and what it leaked

Upstream #2870 moved the admin pages to `/manage/...`, gave them a sidebar, and
split `Parameters.svelte` into nine section files. This fork has its own shell,
routes and Parameters screen, so none of that is adopted. Two lessons:

- **Route edits arrive silently.** Wherever a fork file kept upstream's original
  line, git applied the `/config/` to `/manage/` change without a conflict. It
  reached 16 files, three of them (`CreateUser`, `CreateRole`,
  `CreateAdminRole`) with no conflict at all: saving would have redirected to a
  route this fork does not have. A fourth received a call into upstream's
  sidebar. After any upstream navigation change, grep the merged tree for the
  new route prefix.
- **So do removals.** #2860 (customizable list columns) moved the portal's
  collapsed-groups store into `ItemList`. The fork keeps its own `ItemList`, but
  `store.ts` merged cleanly and lost the export the portal imports, which would
  only have failed at build time. The store is back.

Customizable columns themselves are not adopted: they change `ItemList`'s API
for list-group screens, and this fork's lists are tables and card grids.

### What was ported by hand

Upstream changed screens this fork replaced, so their behaviour was carried
over to the replacements:

- sign-in finishes on the control-plane host (`72fbe4c5`)
- the admin shell shows configuration warnings again. The redesign had dropped
  that banner, and #2817 is why it is now text rather than HTML.
- portal: target names are URL-encoded (#2817), and the empty state says who
  can grant access (#2804). #2801 (keyboard access to database targets) was
  already covered: every card has a real button.
- RDP targets: Kerberos KDC URL (#2754)
- Parameters: Azure Blob Storage recordings and "Serve recordings through
  Warpgate" (#2678)
- new MySQL/PostgreSQL targets default to TLS required (`8b9daba4`)
- credentials: each empty section says what it is for (#2803)

The API changed in exactly three fields (`kdc_url`, `serve_through_warpgate`,
`control_plane_host`) plus the Azure types, and all of them are now used.

### RDP: the fork's IronRDP patch is retired

Upstream #2871 re-vendored `ironrdp-server` on `ironrdp-acceptor` 0.12, which
fixes the malformed access denial itself (UPSTREAM-ISSUES #10). Credentials are
now checked as the Client Info PDU arrives, and a rejection is answered with a
properly framed Set Error Info PDU carrying
`ERRINFO_SERVER_INSUFFICIENT_PRIVILEGES`. So mstsc should now show its message
for that code, not the "server denied the connection" one the previous section
expects. `vendor/` is identical to upstream. The relay fix is Warpgate's own and
stays.

IronRDP does not test that refusal, so `rejection_tests` now does, end to end:
the real server state machine on a loopback socket, a control loop that rejects,
Warpgate's own IronRDP client over TLS, and IronRDP's client-side decoder on
everything the client received.

### Dependencies and advisories

`cargo deny` fails on upstream `main` as it is today: advisories published after
its last dependency bump. Two had semver-compatible fixes and are applied here,
the only lockfile entries that differ from upstream: `libz-sys` 1.1.33 (a zlib
heap overflow) and `rustix` 1.1.6 (unsound `xattr`). Four remain, none of them
fixable by a compatible update:

- RUSTSEC-2026-0459, an SQLite CVE. Exploiting it needs a crafted database and
  WAL file pair on the gateway's own disk. The fix needs `libsqlite3-sys` 0.39,
  which `sqlx` 0.8 cannot take.
- `chrono`, `humantime` and `pin-utils` are unmaintained, with no replacement.

Whether to silence them in `deny.toml` or wait for upstream is a policy call,
not a merge one.

### Migrations

`m00093` makes `log.session_id` nullable (a table rebuild on SQLite, data
kept); `m00095` adds `kubernetes_sessions`. **`m00094` makes role names unique,
and renames duplicates first**: a second role called `dba` becomes `dba (2)`.
Anything that refers to roles by name, such as SSO role mappings, should be
checked after upgrading. `m00079` changed only by refactoring, so its having
already run is harmless.

### Validation

Same containers as before: `rust:1.98.1-bookworm` (the Dockerfile's new image)
for Rust, and `node:24-bookworm` with a JRE to regenerate the clients.

| Check | Result |
|---|---|
| `cargo check --workspace --all-features --all-targets` | passes |
| `cargo test --workspace --all-features` | 633 passed, 0 failed, 2 ignored (Azure tests that need an Azure VM) |
| `warpgate-protocol-rdp` unit tests | 51 passed, including the two new rejection tests and the six relay tests |
| Migrations through m00095, on seeded SQLite schemas | pass |
| `cargo fmt --check`, `cargo cranky --workspace --all-features` | clean, 0 errors |
| `cargo deny check` | fails on the four advisories above, as upstream does; bans, licenses and sources pass |
| `svelte-check` against freshly generated clients | 0 errors, 0 warnings, 1,117 files |
| Biome, `vite build` | the one older styleguide warning; build ok |
| Bundle | 717.2 KB gzipped against the 733.6 KB baseline |
| Release image (`release-no-lto`, from the staged tree) | builds; its own frontend step finds 0 errors |

Not run, as before: the application itself (so no mstsc session and no Python
e2e suite) and MySQL/PostgreSQL migrations, which need live servers.

## Feature gap audit against upstream 7ebeb145, and the Vault UI

### How the gaps were found

Not from memory. Three scripted comparisons of upstream's `warpgate-web/src`
against this fork's, using the committed OpenAPI schemas as the inventory:

1. **Operations.** For every operation in both schemas: does upstream's UI call
   it, does the fork's? Of 157, 141 are called by both. Upstream calls 9 that
   the fork did not, all of them the Vault feature. Seven are called by
   neither UI; of those, only the certificate label PATCH is a UI capability
   (the rest are SSO callbacks, OIDC back-channel logout, and single-item
   GETs whose data the lists already carry).
2. **Fields.** Schema properties upstream's UI references that the fork's
   never does: the Vault fields, an SSH key's `secretBackend`, and a role
   assignment's `grantedAt`.
3. **Edits and enum values.** Fields upstream lets you edit and enum values it
   names. Apart from Vault, these turned out to be already handled, behind an
   `else` branch or under local names.

Behaviour changes with no API surface (sessions ending with a role, ticket
revocation, the database plaintext rule) cannot show up in such a diff, so the
commit list was read for those separately.

### What changed

- Vault: see UPSTREAM-ISSUES #9, "Ported".
- `GET /secret-backends/{id}` now needs `ConfigEdit`, like the list. It was the
  one RBAC gap in that API.
- User detail: when each active role was granted (`grantedAt`), and a note
  that removing a role ends the sessions it admitted (#2789).
- Credentials: certificate credentials can be renamed (label PATCH; neither UI
  offered it).
- Targets list: an "Admin approval" column. Upstream's customizable columns
  (#2860) carry it; this fork keeps its fixed columns, which already show
  everything else upstream's do.
- Database targets: in "Preferred" TLS mode, a note that a database offering
  no TLS will no longer receive the password in plaintext (`8b9daba4`).
- Tickets: revoking also ends sessions opened with the ticket (`d61b051b`);
  the dialog now says so.
- `ui/compat.css`: `--bs-secondary-color`, which upstream's log viewer started
  using (#2794), is mapped onto the muted-text token. It was undefined, so
  that text had silently stopped being dimmed.

### Deliberately not adopted

Upstream's navigation (#2870) and customizable columns (#2860), as at the sync.
Config-file-only settings (the token endpoint allowlist, cluster mTLS,
`control_plane_host`) stay in `warpgate.yaml`; upstream has no API for them
either.

### Validation

Native only; no Docker.

- **Frontend:** the API clients were regenerated locally with the JDK's
  `java.exe`; the `javapath` stub on PATH crashes. `svelte-check` reports 0
  errors and 0 warnings. Biome is clean on every changed file, and the
  binding, class and label audits show nothing new. `vite build` passes:
  726.7 KB gzipped against the 733.6 KB baseline. The Vault screen is a
  4.2 KB lazy chunk.
- **Rust:** the one Rust change is formatted (rustfmt) but was not compiled.
  There are no MSVC build tools, and WSL has no toolchain. It matches the six
  neighbouring handlers line for line.
- **Not run:** the e2e suite, including the updated `test_api.py` case.

## Native LDAP sign-in for imported users

Users imported from (or linked to) an LDAP server can sign in with their
directory username and password. Warpgate checks the password by binding to
the server as the user at every login, and stores nothing derived from it.

### The switch, and upgrades

`ldap_servers.authenticate_users` (migration `m00096`), shown as "Users sign
in with their directory password" on the server's screen. It is **off for
existing servers**, so upgrading changes nobody's login. New servers created
from the UI start with it on; the API's own default stays off, so an older
client creates the server it always did, and `PUT` without the field keeps the
current value.

`User::Model::ldap_password_server` is the one place that decides whether a
user's password belongs to the directory. Every path asks it: password
validation, the credential policy, OTP enrolment, the admin and self-service
password endpoints, and `recover-access`.

### How a password is checked

`warpgate_ldap::authenticate_user`:

1. Refuses a server whose TLS mode is `Disabled`. The admin API refuses to
   turn the switch on without TLS too. `Preferred` is as strict as `Required`
   here, because `ldap3` fails the connection when StartTLS fails rather than
   carrying on in plaintext.
2. Refuses an empty password before contacting anything. A simple bind with a
   DN and no password is an *unauthenticated* bind (RFC 4513 §5.1.2), and many
   servers answer it with success.
3. Finds the entry with the service account, **by the object UUID** the user
   was imported with, through the server's user filter. So a rename or a move
   in the directory is followed, and an entry the filter no longer matches is
   refused. That is where a filter excluding disabled accounts takes effect.
4. Binds as that DN with the password, on a connection of its own. The
   directory applies its own restrictions: disabled, locked and expired
   accounts, expired passwords, logon hours. AD's reason (`data 533`, `775`,
   and so on) is decoded for the log.

A result that is about the user (`49`, `32`, `50`, `53`) is a rejection.
Anything else (busy, unavailable, `strongerAuthRequired`) is an error. The
whole exchange is bounded at 20 s.

### Security decisions

- **No fallback.** For these users, local password rows are never consulted,
  even when the directory is unreachable. Otherwise a password could outlive
  the directory disabling the account. Creating a local password for them is
  refused (409, admin and self-service). Old rows are ignored, and the UI marks
  them safe to delete.
- **Lockout.** All of this sits behind the one `submit_credential` chokepoint,
  so the IP block and user lockout checks run before any bind. A rejection
  counts as a failed attempt like a wrong local password. An *error* (the
  directory could not answer) does not, so an outage cannot lock everyone out
  once it ends.
- **What clients see.** A rejection looks exactly like a wrong local password.
  An error reaches the client only through `UserFacingReason`: "LDAP server
  could not check the password", "LDAP connection failed", and so on, with no
  DN, host or server text. The specific reason goes to the server log.
- **Remembered approvals.** The stored-credential identity is the entry's UUID.
  Its fingerprint covers the server, the entry and the directory's
  `pwdLastSet` / `pwdChangedTime` when readable. Changing the password in the
  directory therefore ends remembered approvals, as replacing a local password
  does.
- **Deleting a server** that signs users in is refused while users are linked
  to it (409). Users of a vanished server would silently go back to local
  passwords, and that should be a decision, made by turning the switch off.
- **`recover-access`** unlinks a directory-authenticated user, because the
  password it sets would otherwise never be checked. The prompt says so.
- Certificate verification off is allowed, since it is the operator's call,
  but the server screen warns that it exposes passwords to anyone on the path.

### API surface

- `LdapServerResponse` / `Create…` / `Update…`: `authenticate_users`.
- `DELETE /ldap-servers/{id}`: new 409.
- `POST /users/{id}/credentials/passwords`: new 409.
- `GET /users/{id}/ldap-link` (`get_user_ldap_link`, any admin, like
  `get_user`): server id, server name, `password_authentication`. The user
  screen needs it without `ConfigEdit`.
- Gateway: `CredentialsState.ldap_password`, and a 409 from
  `change_my_password`.

The committed schemas were edited by hand (cargo cannot run here) and the
clients regenerated from them.

### Validation

- **Rust:** formatted, not compiled; there is no MSVC toolchain, and WSL has
  none either. Unit tests were added but not run. In `warpgate-ldap`: the bind
  result classification, AD sub-codes, the TLS refusal and the empty-password
  refusal. In `warpgate-core` (sqlite): no fallback to a local password, no
  bind without TLS, local passwords kept while the switch is off, and Password
  offered by the policy without a stored one.
- **Frontend:** clients regenerated; `svelte-check` 0 errors and 0 warnings;
  `vite build` passes.
- **Not run:** anything against a real directory. The e2e suite has no LDAP
  server, and its LDAP endpoints short-circuit under `WARPGATE_UNDER_TEST`.

## Parameters: a strip that sat on the top bar, and a centred column

Three causes. None of them is in the shell, which already keeps its main
column from widening the page (`min-width: 0` on `.wg-shell-main` and `main`).

1. **Two sticky elements on one line.** The top bar is
   `position: sticky; top: 0; z-index: 10`. SectionedForm's link strip was
   the same, and comes later in the DOM, so once scrolled it painted over
   the middle of the top bar. It also appeared only after its own top
   reached 0, which is the moment it covered the bar. It now sticks at
   `--wg-topbar-height`, below the bar, with z-index 9, and is always
   visible. That also fixes the target screen, the other SectionedForm user.
2. **The strip's own scrollbar.** Twelve sections never fit a 48rem column,
   so the strip showed a native horizontal scrollbar with arrow buttons. It
   still scrolls, but only inside itself. The scrollbar is hidden, the edges
   fade where there is more, and the current section is scrolled into view
   within the strip without moving the page.
3. **A legacy wrapper.** Parameters used `container-max-md`, a 48rem column
   centred in the canvas. Every redesigned screen left-aligns, so this one
   sat in the middle of a wide screen behind a large empty margin. It is now
   left-aligned at 62rem. SectionedForm switches by **container query**, not
   media query, because the sidebar can collapse. From 56rem it is a sticky
   12rem list of sections beside a 48rem form (the target screen's
   form + docs-column shape). Below that it is the strip. The target
   screen's form column is capped at 48rem, so it always gets the strip.

Section offsets have one source. SectionedForm sets
`--wg-section-scroll-offset` for its current shape. `Section` uses it as
`scroll-margin-top`, and the scroll spy reads that computed value back as its
line. Before, the offset (top bar + 2rem) was shorter than the top bar plus
the strip, so a section jumped to could land under the strip. A click now
pins the highlight until the smooth scroll settles, and reduced motion gets an
instant scroll.

Spacing: each section was a flat run of controls with no gap, so two selects
in a row touched. Parameters now spaces them by `--wg-space-lg`, as
`.wg-field-stack` does. A `HelpText` sits `--wg-space-sm` under the control it
describes, and consecutive checkboxes are `--wg-space-sm` apart.

Not changed: the top bar and sidebar. Below roughly 700px the 240px sidebar
plus the top bar's fixed-width controls can still exceed the viewport. That is
DESIGN.md's planned <768px drawer, not this page.

Validation: `svelte-check` reports 0 errors and 0 warnings. Biome is clean on
both new files. `vite build` passes, and the compiled CSS contains the
container query and the spacing rules. The remaining Biome formatter notes on
`Parameters.svelte` are in markup this change did not touch, and HEAD has
them too. Not looked at in a browser: per the standing rule, the app is not
run on this machine.

## Native RDP: mstsc had no way to send its password

### What failed

RDP worked from MobaXterm but not from Remote Desktop Connection (mstsc). Two
upstream reports describe the two ways mstsc fails through this listener:

- **No password reaches Warpgate** (warp-tech/warpgate#2623, and a mention in
  #2585). mstsc never asks for a password, Warpgate logs `Authentication
  failed ... reason=invalid credential`, and mstsc reports a protocol error
  (0xd06) or a network error (0x904). It works only after ticking "Allow me
  to save credentials".
- **A black screen after a successful sign-in** (warp-tech/warpgate#2681).
  IronRDP's server sent RemoteFX in a Set Surface Bits command, which mstsc
  draws as black. IronRDP fixed this in Devolutions/IronRDP#2229 (Stream
  Surface Bits for RemoteFX, tested against mstsc on Windows 10 22H2), and that
  code reached this tree with upstream #2871 (`pick_remotefx_codec`,
  `RemoteFxCodec::surface_bits_command` in `vendor/ironrdp-server`). Nothing
  further was changed for it.

The first is this fork's problem to fix. The listener negotiates TLS-only
security (`PROTOCOL_SSL`), not NLA, so credentials come from the Client Info
PDU. FreeRDP-based clients such as MobaXterm always put the password there.
mstsc does so only when it holds a saved credential. Otherwise, as against any
server that does not negotiate NLA, it asks for nothing and expects the server
to sign the user in on screen, as Windows' own logon screen does. Warpgate had
no such screen: it treated the empty password as a wrong one, refused the
connection, and recorded a failed attempt against the user and the address. So
every plain mstsc connection also counted towards lockout.

The negotiation itself was checked and is correct. mstsc requests
`SSL | HYBRID | HYBRID_EX`, the acceptor selects `SSL`, and a client offering
neither gets a well-formed `SSL_REQUIRED_BY_SERVER`. TLS was not the problem:
the #2681 capture shows mstsc completing TLS 1.2 (ECDHE-ECDSA, AES-256-GCM)
against this listener.

### Why not NLA

NLA would make mstsc prompt, but it cannot work for a gateway like this one.
CredSSP authenticates the client with NTLM or Kerberos before the password is
delegated. Checking the NTLM response, and deriving the key that decrypts the
delegated password, needs the user's password (or its NT hash) in advance.
IronRDP's CredSSP server therefore takes one fixed credential
(`ironrdp-acceptor`'s `CredentialsProxyImpl`). Warpgate keeps Argon2 hashes,
signs LDAP users in with a bind, and must never store LDAP passwords. Storing
NT hashes would mean keeping a password equivalent for every user. Kerberos
would need an SPN and keytab per deployment and domain-joined clients. For the
same reason, mstsc's Restricted Admin and Remote Credential Guard modes
(`/restrictedAdmin`, `/remoteGuard`), which require NLA, cannot be supported.
mstsc refuses to connect in those modes.

### What changed

**A sign-in screen** (`server/sign_in.rs`, drawn by
`warpgate_desktop_ui::render_sign_in`):

- **When it appears:** for a viewer whose Client Info PDU carries no password
  and whose username is not a ticket. The RDP connection is let through
  (`AuthVerdict::StartSession`) and Warpgate draws a username and password form.
  The username field holds what the client sent.
- **How credentials are checked:** with the same `authenticate` call as a
  password from the Client Info PDU, so the auth policy, lockout, IP blocking
  and failed-attempt accounting all apply. A second factor follows on the
  existing hold screen, then the banner, then the target.
- **Limits:**
  - Three refused attempts per connection, after which the viewer is refused
    with a reason.
  - 180 seconds in all.
  - Every refusal shows one message. A wrong password and a wrong target name
    fail at different stages of the check, but only after the password has
    been checked, so different messages would confirm a password to anyone
    who pairs it with a made-up target.
- **Keyboard:**
  - Scancodes are read as a US English keyboard (the screen says so), with
    Shift, Caps Lock and Num Lock. Lock state comes from the client's
    Synchronize event.
  - Unicode input (IME, on-screen keyboard) is taken as is.
  - Ctrl+V and Shift+Insert paste the client's clipboard text, for password
    managers.
  - Tab, Up/Down and clicks move between fields; Escape clears a field.
  - A `DOMAIN\` prefix is dropped, since mstsc and FreeRDP drop it into the
    Client Info domain field, which Warpgate ignores.
- **Cost:** the form is visible before anyone has signed in, to anyone who can
  reach the port. It is therefore painted only when it changes, at most once
  per 100 ms, and idles at no cost. The 2FA hold screen's 10 fps animation is
  acceptable only because that screen comes after a valid password.
- **What stays private:**
  - Nothing typed on the form is recorded; recording starts when the target is
    dialed.
  - The client's clipboard text is passed on to the target afterwards, as it
    would have been without the form, unless it was pasted into the form.
    Pasted text is most likely the password.

A wrong password from the Client Info PDU is still refused during the handshake,
as before, so MobaXterm and other FreeRDP clients behave exactly as they did.
The only change for them is that an empty password now opens the form instead
of failing.

**Reasons for refusals after the session has started.** These used to close
the connection with nothing sent, which mstsc reports as a network error. Now
`ServerInput::Disconnect` sends a Set Error Info PDU through IronRDP's
`ErrorInfoDisconnectHandle` first:

| Refusal | Error info |
|---|---|
| Sign-in or second factor failed, or the target is not authorized | `ERRINFO_SERVER_INSUFFICIENT_PRIVILEGES` (as for refused Client Info credentials) |
| Administrator did not approve | `ERRINFO_SERVER_DENIED_CONNECTION` |
| Sign-in timed out | `ERRINFO_LOGON_TIMEOUT` |

The router keeps the display feed open after sending one. Closing it ends the
session too, and the two would race, losing the reason half the time.

**The client's keyboard layout reaches the target.** The target connection used
to declare layout 0, so the target typed the client's scancodes with its own
default layout. A German or Azerbaijani mstsc user got US characters, unlike
over a direct connection. The layout from the client's Client Core Data is now
passed on (`connect_with_keyboard_layout`). This happens only for the standard
IBM-enhanced keyboard type the target connection declares, because a Japanese
or Korean layout needs its keyboard type and subtype too. The web client still
sends 0.

**Diagnostics.** New log lines, at info level unless noted, all inside the
session's span. None of them contains a credential.

- `Viewer completed the TLS handshake and sent its logon info`, with
  `password_supplied` and `domain_supplied`. It marks the point where X.224
  negotiation, TLS, MCS and the Client Info PDU are all through.
- `The viewer sent no password; asking for one on the sign-in screen`.
- `Viewer session activated`, with the client's `keyboard_layout`,
  `keyboard_type` and `monitors`. The capability exchange is done.
- The end of the connection, classified:
  - `Viewer disconnected during the connection handshake, before sending its
    logon info`. Typical when mstsc's user declines its certificate warning.
  - `Viewer disconnected`, for an ordinary close. mstsc closes without a TLS
    close_notify, which used to be logged as a warning on every session.
  - Debug level after refused credentials.
  - The warning `RDP session ended with error` now means a real failure.
- `Authorized` now carries the keyboard layout sent to the target.

For a deeper trace of one problem connection, set
`RUST_LOG=audit=info,warpgate=debug,ironrdp_acceptor=debug,ironrdp_server=info`
for the gateway. The default holds IronRDP at warn and `ironrdp_server` at
error. IronRDP's debug output prints the X.224 request and the server's
choice. Its `Credentials` `Debug` impl omits the password.

The portal's connection instructions and the admin protocol notes for RDP
targets now say how mstsc signs in.

### Tests

New tests:

- `server::sign_in`, 25 unit tests:
  - US scancodes with Shift, Caps Lock and Num Lock; chords and the nav
    cluster type nothing; Unicode input.
  - Form validation; the domain prefix; tickets; field limits; paste and the
    clipboard hand-over.
  - Clicks; sizes tracked; disconnect; timeout under paused time; attempts.
  - That an idle form is painted once.
- `server::rdp::outcome_tests`: hang-up classification and the refusal codes.
- `rejection_tests::a_viewer_without_a_password_gets_a_session_and_hears_why_it_ends`:
  the real server state machine and Warpgate's own IronRDP client over TLS
  only, with an empty password, as mstsc sends.
  - The connection must complete, where it used to be refused.
  - A refusal sent over the session must arrive as a readable Set Error Info
    PDU.
  - The frame parser now uses `ironrdp_pdu::find_size`, so the fast-path
    frames after activation do not stop it.
- `warpgate-desktop-ui`: hit-testing matches the drawn fields at three sizes,
  and the form renders on a 200x200 desktop.

**None of it has been compiled or run.** This machine cannot link Rust, and
Docker is off limits here. rustfmt parses and formats every changed file
cleanly. `svelte-check` (0 errors, 1,130 files), Biome (the changed content
is clean; the rest is CRLF noise the HEAD version shows too) and
`vite build` pass for the web changes. On a machine with the toolchain:

```
cargo test -p warpgate-protocol-rdp -p warpgate-desktop-ui
cargo cranky -p warpgate-protocol-rdp -p warpgate-desktop-ui --all-features
cargo run -p warpgate-desktop-ui --example screens   # keys 6 and 7: the sign-in form
```

The image build compiles the code (`cargo build --features
mysql,postgres,rdp-openssl-tls`) but runs no tests.

### Checking it with mstsc

Each case starts from a fresh mstsc with "Allow me to save credentials"
unticked and no saved credential for the host (Windows Credential Manager,
`TERMSRV/<host>`), unless it says otherwise.

| # | Do | Expect |
|---|---|---|
| 1 | Connect with user name `user:target` | Certificate warning if the cert is self-signed, then the sign-in form with the username filled in. The right password reaches the target. Log: `password_supplied=false`, the sign-in line, `Viewer session activated`, `Authorized` |
| 2 | As 1, wrong password three times | The form says sign-in failed twice. Then mstsc reports insufficient privileges, not a network error, and three failed attempts are recorded |
| 3 | As 1, leave the form for over 3 minutes | mstsc reports the logon time limit |
| 4 | As 1 with a domain account and `CORP\user:target`, then a UPN user `user@corp.example:target` | Both sign in |
| 5 | Copy the password, connect, press Ctrl+V and Enter | Signs in; the target's clipboard does not get the password |
| 6 | "Allow me to save credentials", right password saved | No form; straight to the target, as before |
| 7 | Saved, wrong password | Refused during the handshake (insufficient privileges), as before |
| 8 | User with TOTP | Form, then the one-time password screen, then the target |
| 9 | Target that requires approval; deny it | mstsc reports the server denied the connection |
| 10 | German or Azerbaijani keyboard layout | The target types what the keycaps say (in Notepad); the log shows that layout's KLID |
| 11 | MobaXterm, unchanged settings | Works as before; a wrong password is still refused at once |
| 12 | Close the mstsc window mid-session | Logged at info as `Viewer disconnected`, not as a warning |
| 13 | Black-screen check (#2681): a full session with RemoteFX | Picture, not black |

### Not changed, and why

- **NLA toward clients** (see above), and therefore Restricted Admin and
  Remote Credential Guard.
- **The target's own end reason.** When the target ends the session (logoff,
  say), the target-side client keeps only the reason's description string
  (`GracefulDisconnectReason::Other`). The viewer still gets a plain close,
  which mstsc reports as a network error. Passing the code on needs a change
  to the shared `DesktopEvent`, which this work did not risk without a
  compiler.
- **Keyboard layouts on the sign-in form.** Anything other than US English
  would need per-layout tables. Unicode input and pasting work for any
  character.

### Connection quality: findings, not yet changed

The quality half of the request came without its details, so nothing was
changed for it. The investigation found:

- mstsc gets RemoteFX, already at the finest standard quantization (IronRDP's
  default `Quant`: 6 for LL3 up to 9 for HH1, MS-RDPRFX's own table). Turning
  quantization won't sharpen it; only a lossless path would.
- With RemoteFX off, this IronRDP snapshot sends raw 32-bit surface bits,
  about 8 MB per 1080p frame. IronRDP#2411 (merged 2026-11-15, after the
  snapshot) sends RDP 6.0 bitmaps instead. That is the prerequisite for a
  lossless option toward the viewer, the counterpart of the target-side
  "lossless" setting.
- The negotiation response does not advertise the graphics pipeline
  (IronRDP#2470 is open), so mstsc never uses H.264/AVC toward Warpgate.
- #2681's log shows `Encoding bitmap took 158 ms` at 1786x920. Encoding is
  the likely latency cost on large desktops, and worth measuring before any
  tuning.
- The server advertises Refresh Rect but does not repaint on one (noted in
  #2681). mstsc relies on it after Suppress Output, for example when
  restored from minimized.

## RDP performance: frames that queued, and the tile coder

### What was wrong

- **Updates queued instead of merging.** The target client copied every changed
  rectangle into its own buffer and queued it for the viewer: up to 1024 events
  to the frame bridge, 16 into the RDP server, 256 more in front of IronRDP's
  encoder. When the target changed the screen faster than the encoder or the
  link kept up (scrolling, video, dragging a window), those queues filled. The
  viewer then saw the desktop as it had been some hundreds of updates earlier,
  and each queued update could be a whole-desktop image (8 MB at 1080p). The
  client loop also waited on every send, so while the queues were full it
  stopped forwarding the viewer's keyboard and mouse.
- **The RemoteFX tile coder was slow.** Every tile component went through
  IronRDP's `rfx_encode_component`. Its forward DWT walks the tile a column at a
  time with a bounds check per sample, and its RLGR coder writes every code
  through a `bitvec` range store.
- **A minimised mstsc still cost full encode time.** mstsc's Suppress Output
  was recorded by IronRDP but ignored by Warpgate.

### What changed

- `client/damage.rs`: the client records *where* the desktop changed (up to 16
  merged regions). It sends the framebuffer's current pixels for them when the
  next stage has a free slot. It never waits on graphics, so target reads, frame
  acknowledgements and viewer input keep flowing. The pointer shape is kept
  latest-only the same way.
- Queue depths: client events 1024 → 2, server feed 16 → 4, display queue
  256 → 2. At most about ten updates are now between the target and the encoder.
- `vendor/ironrdp-server/src/encoder/rfx_component.rs`: a row-wise forward DWT
  and an accumulator-based RLGR coder, byte-identical to IronRDP's (see
  `vendor/ironrdp-server/PATCHES.md`).
- `server/rdp.rs`: once the target is connected, a viewer that has asked for no
  output for a second is sent nothing until it asks again. The client keeps the
  desktop current meanwhile. Warpgate's own sign-in, second-factor and approval
  screens are never held, and neither is an activation's first frame.

### Not changed

- **H.264 to mstsc.** The server snapshot does not advertise the graphics
  pipeline (IronRDP#2470) and has no AVC encoder; adding one is a new codec
  dependency.
- **Lossless to mstsc.** The snapshot's only lossless path is raw surface bits,
  or legacy bitmaps that reject widths that are not a multiple of 4. It needs
  IronRDP#2411's RDP 6.0 bitmaps.
- **Refresh Rect** still does not repaint. The encoder's diff against what it
  last sent would drop a repaint of unchanged pixels anyway.
- **RemoteFX quantization** is already the finest standard table.

### To run on the build server

```sh
cargo test -p warpgate-protocol-rdp
cargo test -p ironrdp-server --lib rfx_component
cargo cranky -p warpgate-protocol-rdp --all-features
```

Then compare against the previous image at 1920x1080 and 2560x1440:

- scroll a long page;
- drag a window;
- play a video;
- type while the screen is busy;
- minimise and restore mstsc;
- run two sessions at once.

`RUST_LOG=ironrdp_server=warn` shows IronRDP's `Encoding bitmap took N ms`
warnings, for any encode over 10 ms.

## Native RDP: the text cursor that stayed

In mstsc and MobaXterm the pointer turned into the text cursor over a text field
and stayed one after leaving it.

### Why

Warpgate tells the viewer to show its default pointer whenever the target's
pointer is its system default one, cannot be decoded, or (until now) was larger
than 32x32. The vendored IronRDP server never sent that update: its fragmenter
stopped before writing an update with no payload, and the default and the hidden
pointer have none. The viewer kept the last shape it had been sent. Upstream
fixed the fragmenter after our snapshot; `warpgate.patch` now carries that fix
(see `vendor/ironrdp-server/PATCHES.md`).

### Also changed

- Cursors up to 384x384 are forwarded. The 32x32 limit assumed the server did not
  advertise large pointers, and it does; the encoder sends each shape in an update
  the viewer negotiated for its size, or as the default pointer, never as nothing.
- The client sends the default pointer, rather than nothing, for a pointer bitmap
  it cannot convert.
- RemoteFX starts from an output buffer that always fits, so small and thin
  updates are no longer encoded two or three times.
- Changed regions are copied to BGRA a pixel at a time into a sized buffer instead
  of byte by byte, the same bytes, for the browser and native paths alike.

The cursor still goes to one cache slot (0) on the viewer, overwritten by each new
shape, which the specification allows; the target's own cache is not mirrored.

### To run on the build server

```sh
cargo test -p warpgate-protocol-rdp
cargo test -p ironrdp-server --lib encoder
```

Then in mstsc and MobaXterm: arrow, text field, arrow; window edges (resize
cursors), links (hand), a busy application (wait cursor); type until the target
hides the pointer, then move it.

## Native RDP performance: encoding, writes and the send queue

### What changed

- **RemoteFX messages are encoded once, at their exact size.** Every message used to zero two
  worst-case buffers (about 6 MB each at 1080p) and was encoded again whenever the first was
  too small. Tiles are now encoded in parallel into buffers of their own size, and the message
  is written once. The bytes sent are unchanged.
- **All changed rectangles of an update are encoded together**, in parallel, rather than one
  blocking task and one rectangle at a time.
- **Clients with no codec in common get lossless RDP 6.0 bitmaps, not raw pixels.** Before,
  such a client (a FreeRDP-based one with RemoteFX off, or one offering only NSCodec) got raw
  32-bit surface bits, about 8 MB per 1080p frame. It now gets 64x64 RLE-compressed bitmap tiles,
  the same pixels. RemoteFX clients, mstsc among them, are unaffected.
- **Display updates go out in writes of up to 64 KB**, not one TLS flush per 16 KB PDU, and
  the relay to the viewer's socket moves up to 64 KB per write instead of 8 KB.
- **The viewer socket's unsent queue is bounded to 256 KB** (`TCP_NOTSENT_LOWAT`, Linux). On a
  slow link the kernel would otherwise queue megabytes of frames, which the viewer saw late,
  one after another; now the server waits and the target client merges what changes meanwhile.
- **Instrumentation.** One info line per activation says which graphics the viewer
  negotiated (`Viewer graphics`). With
  `RUST_LOG=audit=info,warpgate=info,ironrdp=warn,ironrdp_server=error,ironrdp_server::graphics=debug`
  a summary follows every 10 seconds: updates, kbit/s, and average and worst encode and write
  times. Write time is waiting on the network or the viewer; encode time is CPU.

The browser path is unaffected: it shares only the target-side client, which this does not
change.

### To run on the build server

```sh
cargo test -p ironrdp-server --lib encoder
cargo test -p ironrdp-server --lib display_write_tests
cargo test -p warpgate-protocol-rdp
just clippy
```

Then, in mstsc and MobaXterm, check the `Viewer graphics` line for each, and compare against
the previous image at 1080p, 1440p and 4K: scroll a long page, drag a window, play a video,
type while the screen is busy, and run two sessions at once, with the debug summary on. Over a
throttled link (for example `tc qdisc add dev <if> root tbf rate 20mbit burst 32kbit latency
50ms`), typing and window drags should stay current rather than fall seconds behind.

## Native RDP picture quality, and the My targets page

### RemoteFX: why the native desktop looked worse than the browser's

The browser path sends JPEG at quality 90 and re-sends settled areas losslessly. The native
path sends RemoteFX, and three defects in the vendored encoder made it look worse than
RemoteFX should (see `vendor/ironrdp-server/PATCHES.md`, "RemoteFX picture quality"):

- **Quantization rounded down** instead of to the nearest step: every slightly negative detail
  coefficient went out as a whole step below zero. That showed as noise around text, blotchy
  gradients and colour fringes. It now rounds, as FreeRDP's encoder does.
- **Edge tiles were padded with mid grey**, which rang back into the picture along the right
  and bottom of each changed area: a seam around every updated line of text. They are now padded
  with their own last column and row.
- **A tile component over 4 KB failed the update and ended the session.** It is now encoded
  again with up to 64 KB.

On top of that, Warpgate now asks for finer quantization for native viewers
(`VIEWER_REMOTEFX_QUANT` in `warpgate-protocol-rdp/src/server/rdp.rs`: whole precision in every
sub-band but the three finest, which lose one bit, against up to three bits by default). That
costs more bytes per changed tile, an estimated tenth to a quarter. The `Viewer graphics` log
line names the quantization a viewer got. The bitstream format, codec negotiation and the
browser path are unchanged. A target whose own compression is `remotefx` still sends Warpgate a
lossy picture; `lossless` in the target's RDP options avoids that where the link allows.

### My targets

A full-width top bar (brand, My targets and Ticket requests where self-service is on, Admin,
the account menu with an avatar), and a wider page for the target grid only. Search, protocol
chips with counts and the list options now sit in one toolbar above the list, outside the list
the protocol filter re-mounts. A protocol change no longer clears the search or drops the focus,
and `/` focuses the search. Cards have a protocol icon, a fixed foot for the action, the public
host or default database where the target has one, and group headers span the grid.

### To run on the build server

```sh
cargo test -p ironrdp-server --lib encoder
cargo test -p warpgate-protocol-rdp
just clippy
cd warpgate-web && npm run check && npm run lint
```

Then compare mstsc and MobaXterm against the previous build on text, coloured text (an editor
or `ls --color`), gradients and photographs, check the `Viewer graphics` line shows
`quantization 6,6,6,6,6,6,6,7,7,7`, and compare bandwidth with
`ironrdp_server::graphics=debug`. Check My targets at desktop, laptop and phone widths, in dark
and light themes, with one, several and grouped targets.

## Session recordings: one click from the session list

Recordings used to be reachable only from a session's timeline, through a small badge
("Desktop session"). Now:

- **Sessions list.** A Recording column for administrators who may view recordings:
  - **Watch** (play icon) opens the player directly; **Watch live** while the connection is
    still being recorded; **+N** says how many more the session has.
  - A Kubernetes API log gets **View log**, a forwarded connection's traffic **Capture**.
    Neither gets a play action, since neither plays.
  - Otherwise it shows Processing, Expired or Not recorded.
  - **Has recording** filters on the server, so paging and totals stay right.
- **Session page.** A Watch action beside the title, then three sections: Timeline,
  Recordings and Log.
  - Recordings lists every recording grouped by target connection, with its type,
    details (channel, forwarded host, pod), start, duration, state and action. Captures
    download directly.
  - Recordings now come with the session itself. The separate per-second request
    returned 403 for administrators who may view sessions but not recordings, and broke
    the whole page for them.
- **Player page.** A Back to session link, the recording's type, user, target, start,
  duration and state, and a one-byte availability check first. A file that is gone shows
  "no longer available" instead of a spinner that never ends. So do empty recordings,
  missing permission and server errors. Recordings still processing or past retention get
  a notice.

**API (admin).** Both changes are additive.
- `UserSessionSnapshot` gains `recordings` and `recording_count`. They are filled only
  for callers with `RecordingsView`. The list sends the five most relevant per session,
  the detail endpoint sends all of them.
- `GET /sessions` gains `has_recording`, which requires `RecordingsView`.
- Each recording has a server-computed `state`:
  - `Live`: its connection is open.
  - `Processing`: the connection closed under five minutes ago and the recording is not
    finalized.
  - `Available`
  - `Expired`: past `log.retention`, by the cleanup's own rule.
- The committed `openapi-schema.json` was updated by hand to match. Regenerating it with
  `just openapi-all` should give the same content.

**To run on the build server:**

```sh
cargo test -p warpgate-admin sessions_list
cd warpgate-web && npm run check && npm run lint
```

Then:
- An administrator with recording access sees the column and filter.
- One without it sees neither, and the session page still opens for them.
- RDP, VNC, SSH (shell, exec and port forward) and Kubernetes sessions each show the
  right action.
- Watch live works on an open session.
- Deleting a recording's file on disk gives the "no longer available" message.
- Both Comfortable and Dense table modes look right.

## RDP: Windows account access control

> **Superseded** by [Unified Access Control](#unified-access-control-user-target-account): the
> "Sign in with" modes became target accounts, and who may use them became assignments.
> The logon enforcement and single-password parts below still hold.

Each RDP target says which Windows account a user may sign in as. Warpgate enforces that for
browser and native (mstsc, MobaXterm, FreeRDP) connections alike: both go through the same
shared code (`warpgate-core/src/rdp_account.rs` and the RDP client in
`warpgate-protocol-rdp/src/client`).

### The three sign-in modes ("Sign in with", on the target's RDP options)

- **Managed account**: `auth.kind = "password"`, as before. The stored username and the
  stored or Vault password; users never see the password.
- **Active Directory Authentication** (formerly "My domain account"): `auth.kind = "domain_account"`. The account is the directory entry
  the Warpgate user is linked to (`ldap_server_id` + `ldap_object_uuid`), never one a client
  names. The user types its password once; it is checked by an LDAP bind as that entry
  (LDAPS/StartTLS only) before the target is dialed. Users not linked to a directory are
  refused with "not linked to a directory account".
- **Assigned Windows account**: `auth.kind = "local_account"` (new), with
  `accounts: [{ username, users: [user ids] }]`. An administrator lists the accounts and
  assigns each to Warpgate users. A user may only choose among the accounts assigned to
  them, and types its password once; the target checks it. No LDAP is needed.
  - `name` takes the target's Domain field (shown as "Computer name" in this mode),
    `COMPUTER\name` names it explicitly, `.\name` is the target's own, and a UPN is allowed.
  - Nothing is stored except the assignment: no password.

### One password prompt, after authorization

- The order is: Warpgate sign-in, then MFA, then approval, then the account password, then
  the target.
  - Before the approval is requested, `plan_sign_in` checks that the user has an account
    to use. A user with none is refused at once, both in the browser
    (`POST /web-desktop/sessions` returns 400) and in native clients (a message on screen,
    then disconnect).
- The browser no longer sends a password in `POST /web-desktop/sessions`; the
  `domain_password` field and `GET /web-desktop/targets/{id}/account` are gone.
  - Once the session is approved, the server sends a `sign_in` message on the session's
    websocket: the kind, the target, the accounts to choose from, and the last error.
  - The browser answers with `{type: "sign_in", account, password}`. That message never
    reaches the target as input, nor the recording.
  - It is asked again after a reload, and allows 3 attempts within 180 seconds.
- Native clients see the password screen after approval.
  - For assigned accounts, the account field cycles through the user's accounts with Up
    and Down (or a click), and cannot be typed into. Switching accounts wipes the password.
- The verified password goes to Windows by CredSSP/NLA with autologon, so Windows signs the
  session in without showing its own sign-in screen. The "Interactive logon" option now
  applies only to managed accounts: these two modes always delegate credentials.

### Account enforcement at the target (what stops account switching)

- `verify_sign_in` (shared) only ever resolves an account from the user's own directory
  link or their assignments.
  - A request naming another account is refused and logged.
  - `connect_with_keyboard_layout` checks again that the resolved credentials belong to the
    admitted user and to the target's mode.
- The RDP client reads every Save Session Info PDU from the target, before IronRDP
  processes it, in `client/logon.rs`. These PDUs are Windows' report of who logged on: a
  NetBIOS domain or computer name, plus an account name. IronRDP asks for them with
  `INFO_LOGONNOTIFY`.
  - The client compares each report with the account Warpgate signed in with (the
    `LogonIdentity`).
  - On a mismatch it ends the session immediately. This covers the first logon, and any
    later one: Windows' sign-in screen, lock screen or "switch user".
  - The browser shows the reason; a native client gets a refusal.
  - The refusal is audited as `TargetLogonRefused`, with both the Warpgate user and the
    Windows account.
- Domain accounts match on `sAMAccountName`, against any known name of the domain:
  - the NetBIOS name from AD's `msDS-PrincipalName`, now requested from the directory;
  - the target's Domain field;
  - the DNS domain, and its first label.
  - A logon reported by UPN matches the entry's UPN.
- Managed accounts match on the stored name and domain.
  - Assigned accounts match on the assigned name and computer.
  - Where no domain is known, the first logon's domain is pinned, and later logons must
    match it.
- Keystrokes typed before Windows confirms the logon are not recorded. For managed
  targets, this was already true only on interactive-logon targets; it now also applies to
  the two typed-password modes. So a Windows prompt that appears anyway does not leak
  the password into the recording.
- `TargetLogon` audit events now carry `target_account` (DOMAIN\user, as Windows reported
  it). A connect log line gives the Warpgate user, the target, the mode and the account.

### Limitations

- Managed targets with "Interactive logon" are monitored, not restricted. The logon's
  account is audited, but any account may be used. The admin form warns about this.
- If a target ignores autologon, Windows still shows its own prompt. The usual cause is the
  GPO "Always prompt for password upon connection" (`fPromptForPassword`); "Do not allow
  passwords to be saved" or Remote Credential Guard settings can also do it.
  - Warpgate cannot suppress such a server-side policy. Turn the setting off for these
    hosts.
  - The account check still applies to anything typed there.
- A logon notification without an account name (Plain Notify) is accepted as the account
  Warpgate signed in with. Per MS-RDPBCGR 3.3.5.10.1, Windows names the account whenever it
  differs, or whenever the client asked, which IronRDP does.
- Ending a session closes the RDP connection. Windows keeps a disconnected session for the
  wrong account under its own policies; set "End a disconnected session" accordingly.
- For a local account written without a computer name, the first logon's domain is pinned.
  - That first logon is Warpgate's own autologon, unless the target forces its own
    sign-in prompt.
  - Set the Computer name for strict checking.
- A domain whose NetBIOS name differs from the DNS first label is recognised through
  `msDS-PrincipalName`, if the service account can read it, or through the target's Domain
  field set to the NetBIOS name. Otherwise logons are refused, with the reported account in
  the message.
- A wrong local-account password is refused by the target (NLA) and ends the session. The
  user then has to reconnect, and approval is asked for again. Domain passwords are
  checked with LDAP first, so those can be retried.
- IronRDP's connector keeps its own copy of the password, in a plain `String`, until the
  connection is set up. It is freed but not wiped, as for managed passwords.
- Windows-side hardening is still recommended:
  - restrict "Allow log on through Remote Desktop Services" to the intended accounts and
    groups;
  - hide Fast User Switching (`HideFastUserSwitching`);
  - set "Interactive logon: Do not display last signed-in".

### To run on the build server

```sh
cargo test -p warpgate-common a_local_account_target_keeps_assignments_and_no_secret
cargo test -p warpgate-core rdp_account
cargo test -p warpgate-desktop-ui
cargo test -p warpgate-protocol-rdp
just clippy
cd warpgate-web && npm run check && npm run lint
```

The two `openapi-schema.json` files were edited by hand. Running `just openapi-all` should
produce the same content.

Then test by hand, in the browser and in mstsc/MobaXterm:
- **Domain account.**
  - The password is asked once, after approval, and Windows opens with no second prompt.
  - A wrong password shows "incorrect" and can be retried.
  - Disabled, locked and expired accounts show their own message.
  - An unlinked local user is refused before the approval is requested.
- **Assigned account.**
  - Only the user's own accounts are offered.
  - A user with none is refused up front.
  - A forged account name over the websocket is refused.
- **Switching accounts.** Lock the Windows session, or switch user, and sign in as another
  account. Warpgate ends the session, and the audit log shows `TargetLogonRefused`.
- **Logs and recordings.** The recording and logs contain no password. `TargetLogon`
  shows both the Warpgate user and the Windows account.

## Account access: user, target and remote account

> **Superseded** by [Unified Access Control](#unified-access-control-user-target-account):
> bindings became assignments of target accounts (migration m00098), assignments are
> mandatory, and the native-RDP single-password behaviour below is unchanged.

Administrators can now assign which remote account a Warpgate user may sign in to an RDP or
SSH target as. The UI is **Access → Account access**. The data model is
`target_account_bindings`, added by migration `m00097`. Every connection resolves the account
on the server, from the admitted user and target, in shared code: `warpgate-core/src/account_binding.rs`
and `warpgate-core/src/rdp_account.rs`.

### The model

- **One row per assignment** (`warpgate-db-entities/src/TargetAccountBinding.rs`).
  - Fields: `user_id` and `target_id` (both cascade on delete), `account_kind`,
    `account_name`, `ldap_server_id` and `ldap_object_uuid`, `username_format`,
    `auth_method`, `enabled`, `expires_at`, `created_by`, `created_at`, `updated_at` and
    `account_key`.
  - A unique index on `(user_id, target_id, account_key)` stops an account being assigned
    twice. A second index is on `target_id`.
  - No row ever holds a password.
- **Account kinds.**
  - `directory`: the user's linked LDAP/AD account.
  - `local`: a named account of the target, such as `WIN-SRV-01\support` or `deploy`.
  - `managed`: the target's configured account, with its stored or Vault credential.
- **Directory accounts are not stored by name.** The row records the user's LDAP link at
  assignment time. It works only while the user is linked to that same entry on that same
  directory, so relinking the user, or a second directory with the same entry UUID, does not
  carry it over. The name used to sign in is read from the directory each time, in the
  chosen format:
  - `upn`;
  - `down_level` (`CORP\name`);
  - `account_name` (`name`);
  - `account_at_domain` (`name@dns.domain`, SSSD's fully-qualified form).
- **Combinations** are checked in `check_combination`, both when an assignment is saved and
  when it is used:
  - RDP directory account: `directory_password`.
  - RDP local account: `typed_password`.
  - RDP managed account: `target_credential`, only on a target with a stored password.
  - SSH: `target_credential` only. A local or directory account also needs the target to
    authenticate with Warpgate's keys, a Vault-signed certificate or an AWS role, because
    an SSH target's stored password belongs to its configured account.
  - Typed or forwarded passwords are refused for SSH (see "Not supported" below).
- **Enforcement policy.** This never widens access, and existing targets behave as before.
  - A user with assignments on a target may use only their active ones: enabled, not
    expired, and with an unchanged link.
  - A user with assignments of which none is active is refused.
  - A user with none signs in as the target is set up, unless the target has
    `require_account_binding` set. That is the new "Require an account assignment"
    checkbox on the RDP and SSH options, and with it such a user is refused.
  - An assignment never grants access to a target. The user's roles still decide that, and
    the admin UI warns when they do not.

### Backend

- **Admin API** (needs the `AccessRolesAssign` permission):
  - `GET /account-bindings?user_id&target_id`
  - `POST /account-bindings`
  - `PUT /account-bindings/{id}`
  - `DELETE /account-bindings/{id}`
  - `GET /account-bindings/options?user_id&target_id`: the user's directory account as
    each format names it, read live; the target's configured local accounts and managed
    account; and the methods each kind can use.
  - Changing, disabling or revoking an assignment ends the user's live sessions on that
    target (`close_sessions_on_target`).
  - Audit events: `AccountBindingCreated1`, `AccountBindingUpdated1`,
    `AccountBindingRevoked1` and `AccountBindingRefused1`. The last is emitted for a
    forged or foreign binding id, an account not assigned to the user, or no usable
    assignment.
- **Gateway API:** `GET /targets/{id}/accounts` returns only the signed-in user's own accounts
  on a target, authorized as starting a web session is. `POST /web-ssh/sessions` takes an
  optional `account_binding_id`, which is looked up only among the caller's own bindings
  on that target.
- **RDP** (`rdp_account.rs`).
  - `plan_sign_in` turns the user's bindings, or the target's own setup when they have
    none, into a list of choices.
  - `verify_sign_in` rebuilds that list on the server and accepts a choice only from it.
    The choice is named by binding id or by account name.
  - The result is an `AuthorizedSignIn`, which only this module can create.
    `warpgate_protocol_rdp::connect` takes it and refuses one made for another user or
    target.
  - The logon check from the previous section (Save Session Info) applies to whichever
    account was chosen.
- **SSH.** `resolve_approved_ssh_chain` is the single place where both browser and native
  SSH connect.
  - It sets the destination's username to the bound account, and leaves jump hosts with
    their own accounts.
  - SCP, SFTP and port forwarding all run over that same connection, so the binding covers
    them too.
  - Browser SSH lets the user choose when they have several accounts. Native SSH uses the
    first one assigned (see "Not supported").

### Native RDP: one password per connection

- The password the viewer signs in to Warpgate with is kept for that connection only. It
  comes either from the Client Info PDU or from Warpgate's sign-in screen.
  - It is held in memory as `SignInPassword` (`Zeroizing<String>`) and wiped when dropped.
  - It is never logged, stored or recorded.
  - It is usable for 5 minutes (`SIGN_IN_PASSWORD_REUSE_WINDOW`).
  - It is dropped if sign-in fails, approval is denied, or the viewer leaves.
- After MFA and approval, if the user's only choice is their own directory account,
  `reuse_sign_in_password` signs the target in with that password, and nothing more is
  asked. This happens only when:
  - the user's LDAP server has `authenticate_users` on, which means that password was
    checked by binding as this very entry;
  - the password is checked with the directory again at that point.
  - It is never offered to a local account or to anyone else's account.
- If there are several choices, the password screen offers them: the user steps with Up and
  Down and cannot type a name.
  - Leaving the password empty on the directory account uses the sign-in password.
  - The managed account needs no password.
- If the password cannot be reused, Warpgate asks for the account's password once, on its
  own screen. Reasons: the approval took more than 5 minutes, the server does not check
  Warpgate passwords against LDAP, or a ticket was used.
- Windows then signs in with NLA/CredSSP and autologon, so it does not prompt again, unless
  its own policy forces it (see "Prerequisites").
- The browser asks for the directory password once, after approval, over the session
  websocket. A browser login is a separate session, so its password is not kept.

### Prerequisites on the targets

- **Windows.**
  - Turn off "Always prompt for password upon connection" (`fPromptForPassword`). With it
    on, Windows shows its own prompt whatever Warpgate does.
  - Limit "Allow log on through Remote Desktop Services" to the intended accounts.
  - Hide Fast User Switching.
  - Set "End a disconnected session".
  - Warpgate ends any session that logs on as an account other than the chosen one
    (Save Session Info). It cannot stop that logon from happening on the server.
- **Linux (SSSD / realmd).**
  - The server must know the directory user under the chosen name format.
    `account_at_domain` is realmd's default; use `account_name` with
    `use_fully_qualified_names = False`.
  - It must also trust Warpgate's credential for that user: Warpgate's SSH public key in
    the user's keys (for example SSSD with `ldap_user_ssh_public_key`), or the Vault SSH
    CA with a matching principal.
  - `sudo`, `su` and similar remain under the server's own policy.

### Not supported, and why

- **Choosing among several accounts in native SSH.** The SSH username has no room for an
  account (`user:target` is already parsed everywhere), so native SSH uses the first account
  assigned. Browser SSH lets the user choose.
- **Forwarding a user's password to SSH targets.** It is not implemented. SSH bindings use
  the target's key- or certificate-based credential.
- **Per-account stored passwords for local accounts.** Local accounts take a password typed
  at connection time; only the target's one managed account has a stored credential.
- **Remote account discovery.** Accounts are registered by hand and marked "configured, not
  checked". Warpgate never creates or changes accounts on targets.
- **Recording the binding id in session records.** It is not stored there. It appears in the
  connection log lines and in the audit events.

### Automated tests added

- `warpgate-core/src/account_binding.rs` uses a migrated in-memory SQLite database. It
  covers:
  - an assigned account being used, and unassigned ones refused;
  - forged and other users' binding ids;
  - disabled and expired bindings;
  - strict versus lenient targets;
  - directory relinking, including across two directories;
  - local assignments staying on their own target;
  - unsupported combinations.
- `warpgate-core/src/rdp_account.rs` covers:
  - choice selection by binding id and by name, with forged ones refused;
  - a managed-only plan needing no prompt;
  - the sign-in password never being offered to a non-directory account.
- `warpgate-protocol-rdp/src/server/sign_in.rs` covers which accounts may go without a
  typed password.
- `warpgate-admin` covers validation of local account names.
- `TargetAccountBinding` covers its account keys.
- The existing migration round-trip test now runs `m00097` up and down.

### On the build server

```sh
cargo test -p warpgate-core account_binding
cargo test -p warpgate-core rdp_account
cargo test -p warpgate-db-entities
cargo test -p warpgate-db-migrations
cargo test -p warpgate-protocol-rdp
cargo test -p warpgate-admin account_bindings
just clippy
just openapi   # regenerates the TypeScript clients from the committed schemas
cd warpgate-web && npm run check && npm run lint
```

Both `openapi-schema.json` files were edited by hand. Running `just openapi-all` should
produce the same content.

The integration scenarios cannot run here. These need a real Windows host, an AD directory
and an SSH server:
- mstsc and MobaXterm with a single password entry;
- account switching at the Windows logon or lock screen;
- browser and native SSH as `deploy` and as a directory account;
- SFTP and port forwarding with a binding;
- jump hosts.

## Unified Access Control: user, target, account

One model now decides who may connect to what, and as which remote account:

```
user → target → account → (MFA, approval, session policies)
```

An **assignment** is the whole permission: to reach the target, and to sign in there as
the account. Users connect only through an assignment that is in force. Holding a role
grants nothing by itself, and nor does a target having a credential. There is no optional
switch and no legacy fallback.

### The three parts

- **Targets** hold connection settings only: host, port, TLS, Kerberos KDC, jump host,
  interactive logon. They no longer name an account.
  - The RDP "Sign in with" dropdown is gone, and so are the RDP per-user account lists and
    the "Require an account assignment" checkbox.
  - The username and credential fields of RDP, SSH, MySQL and PostgreSQL targets are gone
    from the UI.
- **Target accounts** (`target_accounts`, a target's Accounts section). A target holds any
  number of them.
  - Kinds:
    - `local`: an account of the server, such as `WIN-SRV-01\support`, `deploy` or a
      database user;
    - `domain`: a named domain account, such as `CORP\sqladmin`;
    - `directory`: each user's own linked LDAP/AD identity. It names no one. It is
      resolved from the user's verified LDAP link at connection time, and Warpgate keeps
      no password for it.
  - Authentication:
    - `stored_credential`: an encrypted password, a Vault/OpenBao reference, Warpgate's
      SSH keys, a Vault-signed SSH certificate, or an AWS role;
    - `typed_password`: RDP only, typed by the user when connecting;
    - `directory_password`: RDP linked directory account only.
  - `check_account` refuses impossible combinations, both when an account is saved and
    when it is used. Examples: a directory account with one shared password, or a typed
    password over SSH.
  - A credential is stored once, encrypted with the same `StoredSecrets` machinery as
    before, and included in key rotation (`credential_encryption.rs`). It is never
    returned: a password comes back blank, and a blank password on update keeps the stored
    one. Secret references are counted in the secret backend's "used by" list.
  - Each target has at most one **primary account**. It grants nobody anything. It is used:
    - by jump-host hops;
    - by ticket connections from users with no assignment there;
    - by the legacy API fields.
- **Access Control** (admin UI, Access control): the only place access is granted or
  revoked.
  - **Assignments**: every effective assignment, direct or group-derived, with its source,
    status, problem and expiry. There is search, filtering, create and edit, enable and
    disable, revoke, and bulk actions with a dry-run preview.
  - **Access groups**: optional. A group is a role, with the same membership, APIs, SSO
    role mappings and default-role setting.
    - What a group grants is only its rows in `access_group_grants` (target + account).
      Every effective assignment it makes is listed, with the group as its source.
    - Excluding one member from a grant (`access_group_exclusions`) revokes it for them
      alone. Their direct assignments, and the other members, are untouched.
    - Adding or removing a grant shows who gains or loses access before it applies, and is
      audited.
  - **Migration review**: see below.
  - Admin roles are separate and unchanged.

### One resolver

`warpgate-core/src/access_control.rs` is the only place the rules are applied.

- `effective_assignments` works out the direct assignments, plus group grants for active
  memberships, minus exclusions. For each one it records why it cannot be used, if it
  cannot:
  - it is disabled or expired, or the user is excluded;
  - the account is disabled, deleted, belongs to another target, or cannot sign in as
    configured;
  - the user is not linked to a directory, or their link changed since a direct directory
    assignment was made.
- `has_access` and `authorized_target_ids` back `ConfigProvider::authorize_target*`. Every
  protocol's authorization goes through these, along with the portal's target list and the
  periodic `close_sessions_without_access` sweep.
- `resolve_connection` picks the account:
  - the only usable one;
  - or the one the client asked for, by id (browser) or by name (`user:target:account`
    for native SSH and database clients).
  - It is only ever looked up among the user's own usable accounts.
  - Several accounts with none named is refused, with a message saying how to choose.
    Native SSH no longer silently takes the first.
  - Refusals are audited as `AccessAssignmentRefused1`.
- `TargetAuthorization` carries only the client's request, which is just a request.
  Protocols consume the result:
  - SSH: `resolve_approved_ssh_chain` decides at connect time, after approval. SFTP, SCP
    and port forwarding use the same connection.
  - MySQL and PostgreSQL: `admit_account` decides after admission and fills the
    connection's options.
  - RDP: `rdp_account::plan_sign_in` / `verify_sign_in` offer only authorized accounts,
    and the connection carries the chosen account's own stored credential
    (`AuthorizedSignIn::into_parts`).
  - HTTP, Kubernetes and VNC: accountless assignments.
- Tickets stay an explicit, administrator-issued, audited exception. A ticket admits its
  user without an assignment. On a target with accounts, the connection uses the user's
  own assignment if they have one, and the target's primary account otherwise.

### Native RDP: one password, unchanged

The single-password behaviour of "Native RDP: one password per connection" is unchanged.
It now applies to accounts of kind `directory` with `directory_password`:
- the sign-in password is kept in memory for 5 minutes;
- it is checked with the directory again before use;
- it is only ever offered to the user's own directory account;
- logon enforcement (Save Session Info) is unchanged.

### Migration m00098 (`warpgate-db-migrations/src/m00098_unified_access_control.rs`)

m00097 was pushed, and may be deployed, so it is unchanged. m00098 is a new forward
migration that runs at startup, in one transaction on SQLite. It never widens access:

- **Inventory.** Each RDP, SSH, MySQL and PostgreSQL target's configured account becomes a
  primary account, with its credential *moved*. The targets' settings are blanked, so
  nothing is duplicated.
  - RDP "Active Directory Authentication" becomes a linked directory account.
  - RDP "assigned Windows accounts" become local typed-password accounts.
  - Accounts that only appeared in bindings are added too.
- **Roles.** A role that reached a target becomes the same group granting the primary
  account (or the target, for HTTP, Kubernetes and VNC).
  - Members who had m00097 bindings on that target were held to those bindings. They are
    excluded from the group's grant there, and keep only their own.
- **Bindings and RDP-assigned accounts** become direct assignments, but only for users
  whose roles reached the target. They expire no later than the binding or the role did.
- **Pending review.** Anything else waits in Access control → Migration review, granting
  nothing until decided:
  - a role on a target whose accounts were per-user (`ambiguous`);
  - a target with no account (`no_account`);
  - a binding whose user had no role there (`ineffective`);
  - a local binding named like the stored account (`ambiguous`).
- **The report.** Every decision is written to `access_migration_reviews`, including the
  automatic ones. The categories are: migrated, already matching, duplicate, no account,
  overlapping, ineffective, ambiguous.
- **Snapshots.** Session snapshots in removed RDP modes are normalized, so the session
  list keeps showing their target.
- **Untouched.** `target_roles`, `user_roles` and `target_account_bindings` are left as
  they were. Grant changes keep a `target_roles` row in step, for legacy API reads and for
  rollback.
- **Rollback.** `down` puts each target's credentials back in its settings (from its
  primary account, or its typed-password accounts for RDP) and drops the new tables.
  - Changes made in Access Control after the upgrade are not carried back.
  - Back up the database before upgrading.
  - A later migration can drop `target_account_bindings` once rollback past m00098 is no
    longer needed.

**Before upgrading**, preview it against the current database. It writes nothing, apart
from the migration tracking table if the database has none:

```sh
warpgate --config /etc/warpgate.yaml access-migration-preview
```

It prints the counts, every pending item and the full report. After the upgrade, decide
the pending items in the UI. Confirming an item needs an account where the target has
accounts. SSO-managed groups are flagged: their membership keeps coming from the SSO role
mappings, and their grants decide what membership gives.

### Compatibility

- **Legacy target fields.** `username`, `auth` and RDP `domain` in `/targets` requests are
  translated into the target's primary account, which is created or updated. Reads show
  the primary account again, with no secret. The Warpgate UI sends these fields blank.
- **Legacy role-target API.** `POST /targets/{id}/roles/{role_id}` grants the role's group
  the primary account, or the target itself where there are no accounts.
  - With no primary account it answers 409 with an explicit message. It never picks an
    account.
  - `DELETE` removes the group's grants on the target. `GET` reads the `target_roles`
    mirror.
  - The Python integration tests and Terraform keep working through this.
- **Removed.** `/account-bindings*`, the RDP `domain_account` and `local_account` auth
  kinds, and `require_account_binding`. A request with a removed auth kind fails to parse,
  which is an explicit 400.
- **Gateway.** `GET /targets/{id}/accounts` returns `{id, account, kind}`, the user's own
  accounts. `POST /web-ssh/sessions` takes `account_id`, which replaces
  `account_binding_id`.

### Admin API (needs `AccessRolesAssign`, except target accounts, which need `TargetsEdit`)

| | |
|---|---|
| `GET/POST /targets/{id}/accounts`, `PUT/DELETE …/{account_id}` | target accounts (list also for `AccessRolesAssign`) |
| `GET/POST /access-assignments`, `PUT/DELETE /access-assignments/{id}` | direct assignments; list shows all effective ones (`user_id`, `target_id`, `group_id`, `source`) |
| `GET /access-assignments/options?user_id&target_id` | assignable accounts (directory name read live) and current access |
| `POST /access-assignments/bulk` | enable, disable, revoke direct ones; `dry_run` |
| `GET /access-groups`, `GET/POST /access-groups/{id}/grants`, `DELETE …/{grant_id}?dry_run` | groups and their grants, with impact |
| `POST /access-group-grants/{grant_id}/exclusions`, `DELETE /access-group-exclusions/{id}` | exclude or restore one member |
| `GET /access-migration/reviews?status`, `POST …/{id}/confirm`, `POST …/{id}/reject` | migration review |

Both `openapi-schema.json` files were edited by hand. `just openapi-all` should produce the
same content.

### Audit and sessions

- **Audit events:**
  - `AccessAssignmentChanged1`: created, updated, enabled, disabled, revoked, excluded or
    restored, with previous and new state, source and actor.
  - `AccessAssignmentRefused1`.
  - `TargetAccountChanged1`: records the kind of credential, never its value.
  - `AccessGroupGrantChanged1`: records the affected users.
  - `AccessMigrationReviewResolved1`.
- **Ending sessions.** A change that can take access away ends the affected users'
  sessions on the target at once: revoking, disabling, editing, excluding, removing a
  grant, deleting or changing an account, or deleting a group. The periodic sweep catches
  expiry.
- **Connection logs** name both the Warpgate user and the remote account, with the
  account's id and the assignment source.

### On the build server

```sh
cargo test -p warpgate-common account_credentials
cargo test -p warpgate-common options_with_the_retired
cargo test -p warpgate-db-entities
cargo test -p warpgate-db-migrations --features sqlite
cargo test -p warpgate-core --features sqlite access_control
cargo test -p warpgate-core --features sqlite resources
cargo test -p warpgate-core --features sqlite rdp_account
cargo test -p warpgate-admin access_control
cargo test -p warpgate-protocol-rdp
cargo test -p warpgate-protocol-ssh
just clippy
just openapi        # regenerates the TypeScript clients from the committed schemas
cd warpgate-web && npm run check && npm run lint
```

Integration tests, which grant access through `add_target_role` and so also exercise the
compatibility path:

```sh
cd tests && poetry run pytest test_access_control.py test_target_credential_encryption.py
cd tests && poetry run pytest    # the whole suite
```

### Not done, and why

- **Choosing an account in the native SSH menu.** The interactive target menu lists
  targets, not accounts. With several accounts, the user is told to connect as
  `user:target:account`.
- **Kubernetes, HTTP and VNC** have no per-user remote account. Their assignments are
  accountless; the cluster, URL or VNC credential stays on the target.
- **Remote accounts are not discovered, created or checked on servers.**
- **Stored session records** do not get an account column. The account is in the
  connection log lines and audit events.
- **Changing a group's membership** (roles API, SSO, LDAP) is audited as before
  (`AccessRoleGranted1` / `AccessRoleRevoked1`). It does not list each assignment gained or
  lost.

## Access policies: schedules and approvals (m00099)

Access Control says *who* may connect as *which account*. Policies say *when* a connection
may start and whether it then needs an approval. They are written in the Grant Access dialog
(a schedule for one assignment) and in Access Control → Policies (a schedule for a user, an
access group, a target, or a pair). **Nothing here is decided in the browser**: the browser
writes rules down; the server reads them, in each rule's own timezone, when a connection
starts.

### The rules

`AccessRules` (`warpgate-common/src/access_rules.rs`), stored as JSON:

- `timezone`: an IANA name (`Europe/Berlin`). Windows are read in it, daylight saving
  included. Instants are always UTC; the clock is converted per evaluation by `chrono-tz`,
  which carries the IANA database in the binary (no host tzdata, no server-local time).
- `windows`: weekly time ranges, each with days, `start`, `end` and an action (`allow`,
  `require_approval`, `deny`). `end < start` runs overnight (the evening of the chosen day and
  the morning after it); `24:00` is the end of the day. The most restrictive window containing
  the moment wins.
- `outside`: the action when no window contains the moment. No windows at all means "always
  `outside`".
- `approval`: `request_expiry_seconds`, `valid_for_seconds`, `approver_user_ids`,
  `approver_role_ids`.

### Precedence (security first; `warpgate-core/src/access_policy.rs`)

A policy applies to a connection when every scope column it fills in matches (user, access
group the user is an active member of, target, account). A direct assignment's own schedule is
a policy scoped to that user, target and account (`access_policies.assignment_id`), edited with
the assignment and deleted with it. Several can apply; they combine by **restriction, never by
specificity, age or order**:

1. any `deny` denies, and nobody can approve it;
2. otherwise any `require_approval` requires it: the request carries the *shortest* request
   expiry and the *shortest* approval validity among the policies, and whoever approves must
   satisfy *every* policy's approver list;
3. otherwise `allow`.

No applicable policy is `allow`: a connection nothing covers behaves exactly as before. A
policy whose rules cannot be read counts as `deny`. Where the account is not yet settled
(several accounts assigned, none named) a policy on any of them applies, which can only
tighten the result, and a connection that would need an approval is refused with the usual
"choose an account" message instead of asking for an approval that has no account to bind to.
Policies only restrict; they never grant access.

### Where it is enforced

Every protocol already passes through one admission path, so the evaluator sits there rather
than in each protocol:

- `WarpgateServerHandle::start_target_session` (`protocols/handle.rs`): a `deny` refuses with
  `WarpgateError::AccessPolicyDenied` (audited `AccessPolicyDenied1`); approval makes it
  `NeedsApproval`. A connection joining a target session already open in the same user session
  is not a new start, and is neither re-asked nor refused.
- the approval gate (`approvals/gate.rs`, `approvals/policy.rs`), used by SSH, RDP, VNC, web
  SSH and desktop, HTTP, Kubernetes, and (through `db_auth.rs`) MySQL and PostgreSQL.

So native SSH, native RDP (mstsc), the browser clients and the database clients cannot go
around a rule the browser also shows. A schedule never ends a session that is already open.
Revoking, disabling or expiring access still does, as before (the sweep also audits an
expiry now: `AccessAssignmentChanged1` with `action=expired`).

### Approvals

One approval system, extended, not duplicated. A policy's request is a row in
`session_approval_requests` (found, decided and audited like any other) plus a context row
(`access_approval_contexts`, same key): why, which account, `expires_at`, `valid_for_seconds`,
`valid_until`, `used_at`, and the approver lists as they were when it was asked.

- **Two clocks.** The *request* lapses unanswered at `expires_at`; nobody can approve it after
  (`record_decision` refuses and closes it, and it disappears from the approvers' list). An
  *approval*, once given, can start a connection until `valid_until`. Separate settings, both
  checked on the server. An approval's validity is never a session length.
- **Statuses**, derived from the request and its context so they cannot disagree with it:
  `pending`, `approved`, `rejected`, `expired` (nobody answered, or approved but not used in
  time), `used` (a connection started on it), `abandoned` (the connection went away).
- **Bound.** The statement that spends an approval checks the user, the target and the account.
- **Single use.** Spending is one conditional `UPDATE`; of any number of racing connections,
  exactly one changes the row. The approver's scope choice (once / this target / all targets)
  is ignored for a policy's request: it is `Once`, and never remembered.
- **Never an override.** Spending re-evaluates at that moment: a policy that now denies, or an
  assignment that was revoked, disabled or has expired, refuses the connection
  (`AccessApprovalRefused1`).
- **Approvers.** A request names approvers (users and/or access groups) or leaves it to any
  administrator with `approve_sessions`. Nobody approves their own request, not even with
  `targets_edit`. Rejecting stays open to anyone who may see it (it only restricts).
- **Reasons.** Approvers see the policy, the reason, the account, the deadline and who may
  approve; the user is told the same (native SSH message, the web clients' waiting state, the
  HTTP waiting page).

### Audit events (new)

`AccessPolicyChanged1`, `AccessPolicyDenied1`, `AccessApprovalRequested1`,
`AccessApprovalConsumed1`, `AccessApprovalRefused1`; existing `AccessAssignmentChanged1`
gains `expired`; the existing `SessionApproval{Requested,Resolved,TimedOut}1` events still fire
for the same requests. Nothing carries a credential.

### API

`/access-policies` (list, create, update, delete; `access_roles_assign`), `/access-approvals`
(history with statuses; `approve_sessions`). Existing `/access-assignments` create and update
take `rules` (and update takes `remove_rules`); omitting `rules` leaves the schedule alone, so
existing callers are unaffected. `/session-approvals` items gain `policy_name`, `reason`,
`account`, `expires_at`, `valid_for_seconds`, `approvers` and `can_approve`. The OpenAPI schema
was edited by hand (see "API schema is committed").

### Dependency

`chrono` and `chrono-tz` were added to `warpgate-core/Cargo.toml`; `Cargo.lock` was **not**
regenerated here. A build that passes `--locked` fails until it is.

### Tests (written, not run here)

```sh
cargo test -p warpgate-common access_rules
cargo test -p warpgate-core --features sqlite access_policy
cargo test -p warpgate-core --features sqlite approvals
cd tests && poetry run pytest test_access_policies.py test_access_control.py test_admin_approval_*.py
```

### Not done, and why

- **No cron expressions, holidays or date-specific exceptions**: weekly windows only.
- **A window closing does not end a session.** A separate "maximum session length" policy
  would; there is none.
- **The native RDP hold screen** does not draw the reason or deadline (SSH, the browser
  clients and HTTP do); the connection is held and refused as for any other approval.
- **MySQL/PostgreSQL clients** can only be told "denied" or wait; the reason is in the audit
  log and the approvers' view.
- **Approvals do not survive a lost connection**, except over HTTP. A request from SSH, RDP,
  a database client, or the browser's SSH and desktop clients is held by the connection that
  asked, and is abandoned when that connection ends; only HTTP polls with its login session, so
  an approval given there can be used later, within its validity.

---

## HTTP target connections: logging and reliability (December 2026)

Scope: HTTP targets, plus shared code where the same leak or line lived there. Everything uses
the existing `tracing` spans and audit events. **Nothing here has been compiled or run**: it was
checked by reading, `rustfmt --check` and a Python syntax parse.

### What the log says now

Session, user and client IP come from the request spans; the target from the target span.

| What happened | Line | Level |
|---|---|---|
| Access to a target opened / ended | audit `TargetSessionStarted1` / `TargetSessionEnded1` (unchanged) | info |
| A request that worked | `HTTP request`: method, path, status, duration_ms, bytes | debug |
| The target answered 5xx | `…answered with a server error`, `stage="target_response"` | warn |
| The target could not be used | `HTTP target request failed`: `stage`, reason, reference, cause chain | warn |
| A response broke off mid-way | the same message, `stage="response_body"` | warn |
| The client left before the answer | `The client gave up before the HTTP target answered` | info |
| The session was closed mid-request | `HTTP request cut off` / `HTTP response cut off` | info |
| WebSocket | `WebSocket opened` / `WebSocket closed`: reason, bytes each way, duration | info |
| Tunnel failed / upgrade refused | `stage="websocket"` warn / `stage="upgrade"` (info for 4xx, else warn) | |
| Access refused | `HTTP access refused`: `stage` = authorization, access_policy, approval or session | info |
| SSO sign-in failed | `SSO sign-in failed`, `stage="sso"`, with a hint for a lost sign-in cookie | warn |
| Warpgate's own pages and API | reads at debug (incl. the pre-sign-in `auth/state` 404); writes and 4xx info; 5xx warn or error | |

Failure stages: `resolve`, `connect`, `tls`, `response`, `configuration`, `request`. The user gets
a fixed reason and a reference that matches the log line; no host, address or error text.

### Sessions

- A user session opens at sign-in (or on a ticket's first request). Access to a target opens on
  the first request to it; later and parallel requests reuse it, so there are no duplicate
  sessions or approval requests.
- It ends on logout, idle expiry, an administrator's terminate or sign-out, SSO back-channel
  logout, ticket expiry or deletion, and loss of access.
- Losing access (role or group removed, account disabled or deleted) is applied at once or by a
  sweep every 5 s (`close_sessions_without_access`), which closes open WebSockets and streams.
  Observed, not changed: it ends the whole user session, so the user is signed out, not just cut
  off from that target. An access policy's time window closing ends nothing (see above).

### Findings

Line numbers are those of `bee5dbb4`, before the change.

| # | Severity | Finding | Where | Now |
|---|---|---|---|---|
| 1 | High | Whole `Set-Cookie` values logged at warn | `proxy.rs:241,269` | fixed |
| 2 | High | Query strings and full URLs logged | `logging.rs:83-99`, `proxy.rs:392,545,642` | fixed |
| 3 | High | An unparseable SSO token response logged whole, tokens included | `sso.rs:352-356` | fixed |
| 4 | High | DNS, refused, timeout and TLS failures all one "Bad Gateway", no target name | `proxy.rs:421,636` | fixed |
| 5 | High | No connect timeout | `client_cache.rs:19-49` | fixed (30 s) |
| 6 | Medium | Every proxied request at info or warn, no duration or size | `proxy.rs:456` | fixed |
| 7 | Medium | WebSocket message contents at debug | `proxy.rs:658-666` | fixed |
| 8 | Medium | Refusals silent | `catchall.rs:286-304`, `session.rs:170` | fixed |
| 9 | Medium | No end line for WebSockets or broken streams | `proxy.rs:481,705` | fixed |
| 10 | Medium | Redirects to the target not rewritten if its URL had a default port or password | `proxy.rs:213` | fixed |
| 11 | Medium | An odd `Location`, or a cookie without `=`, failed the request with 500 | `proxy.rs:210,282` | fixed |
| 12 | Medium | With `trust_x_forwarded_headers`, any direct client is believed | `request.rs:31` | proposal |
| 13 | Medium | A header ticket spends a use on every request | `middleware/ticket.rs:118-129` | proposal |
| – | Low | Normal `auth/state` 404 at warn, other API 4xx at error; SSO user mistakes at error | `logging.rs:154-172`, `sso_provider_list.rs:113` | fixed |
| – | Low | The stored session id (the cookie value) logged when cleanup failed | `session_storage.rs:153` | fixed |
| – | Low | Ticket refusals had no client IP; header-ticket requests never reached the database log | `lib.rs:319-330` | fixed |
| – | Low | HTTP/2 upload without `Content-Length` lost its body (hypothesis that real clients do this) | `proxy.rs:412` | fixed |
| – | Low | OIDC claim values dumped at debug | `warpgate-sso/request.rs:61-62` | fixed |
| – | Low | Redirect rewriting dropped the fragment; a `//` path could become another server's address | `proxy.rs:213` | fixed |
| – | Low | Hop-by-hop headers (`Keep-Alive`, `TE`, `Proxy-Authorization`, …) forwarded | `http_headers.rs` | left |
| – | Low | Client TLS handshake failures not logged | shared acceptor | left |

Already fine: an `external_host` that does not match the browser's address is logged as
`Session cookie rejected` with both hosts; upper-case letters in a target URL did not break
redirect rewriting.

### Behaviour changes to know about

- Connecting to a target gives up after 30 s with 504. For WebSockets this includes waiting for
  the upgrade response. There is still no limit on an HTTP response, so long polls, event streams
  and large downloads are not cut off.
- A target whose settings can't be used now gives 502 with a reason (was 500).
- A request cookie that can't be read is left out; an unparseable `Location` is passed through.
- Log field `url`/`uri` is now `path`, without query strings. Gateway 4xx is info (was warn or
  error). Anything parsing these lines needs updating.

### Shared code that had to change

`warpgate-common-http` (`logging.rs`, `errors.rs`) also serves the admin API and the Kubernetes
listener, and `warpgate-sso` also serves kubectl token sign-in; the leaks were there, so those
logs change too. SSH, RDP, VNC and database protocol behaviour is unchanged.

### Deliberately left unchanged

- **No response or idle timeout** (proposal 1).
- **A refused target still redirects to the target list** without saying why; the log says why.
  "No such target" and "no access" must keep looking the same to the user.
- **An API 5xx is still logged twice** (once with session context, once with the reference), and
  so is a failed SSO code verification.
- **Hop-by-hop headers**: the list is shared with the cluster proxy and Kubernetes.
- **Client TLS handshake failures**: shared acceptor, and mostly scanner noise.
- **Upload size** is not logged; `bytes` counts the response body.
- `HTTP_PROXY`/`HTTPS_PROXY` in the environment still apply to target connections, and
  `RUST_LOG` at debug/trace for third-party crates can still print headers.

### Proposals, waiting for a decision

1. Per-target response and idle timeouts (config, API, UI).
2. A trusted proxy address list for `X-Forwarded-*` (config).
3. Extra internal hostnames per target for redirect rewriting (config, API). Done on
   2026-12-29, see "HTTP redirects and activity record".
4. `auth/state` answering 200 `NotStarted` instead of 404 (API; UPSTREAM-ISSUES #8).
5. Header tickets not spending a use per request (changes what a use limit means).
6. A page explaining a refusal instead of the silent redirect (UI).

### Tests (written, not run)

Unit tests in `upstream.rs`, `exchange_log.rs`, `proxy.rs`, `catchall.rs`, `logging.rs` and
`warpgate-sso`; end to end in `tests/test_http_proxy_logging.py`. The unit tests call new
functions, so the end-to-end ones are what compare old and new behaviour. Untested: the
session, approval and cut-off lines, the SSO failure line, the WebSocket connect timeout and the
cleanup line. CI's `build.yml` does not run unit tests for `warpgate-protocol-http`,
`warpgate-common-http` or `warpgate-sso`.

```sh
cargo test --all-features -p warpgate-common-http -p warpgate-protocol-http -p warpgate-sso
cd tests && TIMEOUT=120 poetry run pytest --timeout 300 test_http_proxy_logging.py
```

## RDP picture quality (2026-12-29)

Asked for: "make highest connection quality as much as you can". Nothing here has been
compiled as a whole or run against a target.

### Changed

- **Browser viewer, scaled screens.** The desktop is now asked for in screen pixels rather
  than CSS pixels, with the screen's scaling sent to the target (`scale` in the
  create-session body and the resize message), and shown one to one. Before, a screen at
  125% or 150% stretched a smaller picture.
- **Browser viewer, encoding.** A tile that is mostly flat colour (text, window chrome) goes
  as PNG, exact at once. Others go as JPEG at quality 95 (was 90) and are sent again
  losslessly after 1 second of quiet (was 5).
- **Dropped frames.** A viewer that fell behind is sent the whole picture once it keeps up
  again (server side, not recorded), or asks for one (browser side).
- **Target connection.** `lossless` is the default compression for new targets and for
  configurations that do not set it. Existing targets keep their stored value: change it
  under the target's Quality setting. Desktop composition is requested.
- **mstsc.** The scaling it announces in its monitor layout is passed to the target.

### Costs and limits

- More pixels on scaled screens (2.25 times at 150%), so more bandwidth and Warpgate CPU.
- `lossless` needs a fast link between Warpgate and the RDP server.
- A target that ignores the scale factor (xrdp) shows a small interface on a scaled screen.
- mstsc's scaling is known only once it sends a monitor layout; until then the target runs
  at 100%. Reading it from the handshake needs `ironrdp-acceptor` vendored.
- Still not done: H.264 and audio.

### To run on the build server

```sh
cargo test -p warpgate-core -p warpgate-common -p warpgate-web-desktop
cargo test -p warpgate-web-clients-common -p warpgate-protocol-rdp
cargo cranky -p warpgate-core -p warpgate-web-desktop -p warpgate-protocol-rdp --all-features
```

Then by hand: open an RDP target in the browser on a screen at 150% and check that text is
sharp and normal in size, that resizing the window and moving it between screens follows,
and that a video still plays; then the same target with mstsc.

## HTTP redirects and activity record, RDP pointer (2026-12-29)

Asked for: the mouse pointer is missing from RDP recordings; a second redirect in an HTTP
session goes to the main domain; better HTTP session logging so an administrator can audit
the user. The Rust here has not been compiled. The web viewer was checked in a browser with
made-up data, not against a server.

### Changed

- **RDP recordings.** The target's pointer shapes are now recorded and the player draws them.
  For older recordings the player draws a plain arrow where the user's input put the pointer.
- **HTTP redirects.** A redirect stays on Warpgate when it points to the target's address, its
  configured `Host` header, an address listed under the target's "Other addresses of this
  application" (`redirect_hosts`), or the host name the browser used. Any other redirect still
  leaves, and is now logged and recorded.
- **HTTP log lines.** Pages the user opens, and requests other than GET, HEAD and OPTIONS, are
  info lines. The rest stay debug.
- **HTTP activity record.** A new recording kind `http` (`activity.rs`): one line per request
  with time, method, path, status, duration, sizes, redirect and a note. It is on the session
  page with the other recordings, and can be watched live.

### Costs and limits

- The record needs session recording switched on. The log lines do not.
- One record per node and target session. It is finished when the session ends on that node
  or is terminated.
- Bodies, query strings and headers are not recorded. Paths are kept as sent, so an
  application that puts a token in the path will show it.
- Page bodies are not rewritten. A script, link or form that heads for the application's own
  address is caught in the browser instead (2026-12-30, `embed/keepOnWarpgate.ts`): the
  gateway writes the addresses listed under "Other addresses of this application" into each
  HTML page, and the embedded script sends the browser to the same path on Warpgate.
  - **The target's own hostname has to be listed too** for this. The target's URL and `Host`
    header are not written into pages: they can be internal addresses, which a user of the
    target should not learn from Warpgate (found by a security review of the first version).
  - A target that lists addresses gets the embedded script also when the session menu and
    the banner are off.
  - Seen on a real target: a portal whose tiles do `window.location.href = <URL from its
    database>`. No redirect reaches Warpgate, so there is nothing to see in the log.
  - A script is only caught where the browser has the Navigation API (tried in Chromium).
  - `form.submit()` called by a script, to a POST, is not caught. Neither is another host
    that is not listed under "Other addresses of this application".
  - It is a convenience, not a control: the user can type the real address. For a complete
    record the application must be reachable only through Warpgate.
- A page that sends a POST on a timer adds an info line each time.
- If requests arrive faster than the record can be written, what pages load by themselves is
  left out first, and the record gets a line saying how many are missing. Nothing is held up
  to wait for the record.

### To run on the build server

```sh
cargo test -p warpgate-core
cargo test --all-features -p warpgate-common-http -p warpgate-protocol-http
cargo cranky --workspace --all-features
just gitops-schema && git diff --exit-code gitops-schema.json
cd tests && TIMEOUT=120 poetry run pytest --timeout 300 test_http_proxy_logging.py test_http_redirects.py
```

Then by hand: record an RDP session and check the pointer in playback; open an HTTP target
that redirects twice and check that the browser stays on Warpgate; watch its activity record
while clicking through it.

## SSH restricted shell (2026-12-30)

The restricted console that a control policy can offer instead of a shell is now a usable
interactive shell. It is still Warpgate's own prompt: the target never gets a PTY or a shell
that reads what is typed, each line is checked as a command and run on a channel of its own,
and commands get no input. Filtering a real shell cannot be guaranteed, so that was not tried.

- Line editing (arrows, Home, End, Delete, Ctrl-A/E/K/U/W/L), history on up and down, Tab
  completion from the allowed commands and patterns, `help` listing them.
- `cd`, only into the directories a policy lists (`console_directories`, new in the SSH
  rules; no migration, rules without it read as before). Warpgate asks the target where a
  path leads (`cd -P && pwd -P`), checks that place against every policy that refuses a full
  shell, and starts each later command there only if it still resolves to the same place.
  Refusals are audited as `cd` with the path. Needs the target marked "POSIX shell".
- The UI calls it "Restricted shell"; the rule field is still `console`.

Things to know:

- `help` and Tab show the allowed commands to the people covered, and they end up in the
  session recording: keep passwords out of listed commands.
- A directory opened for `cd` also changes what relative paths in allowed commands mean, and
  programs that read settings from the current directory (git, make) read them from there.
- Ctrl-C closes the command's channel and sends INT; without a PTY a silent program may keep
  running on the target (as before).
- Wide (CJK) characters misplace the cursor while a line containing them is edited.

Not compiled when written: no Rust build is possible on the workstation. On the build server:

```sh
cargo test -p warpgate-common -p warpgate-core -p warpgate-protocol-ssh
cargo cranky --workspace --all-features
cd tests && TIMEOUT=120 poetry run pytest --timeout 300 test_control_policies.py
```
