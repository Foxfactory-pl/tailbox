# 1. Rust, GTK4 and libadwaita

* Status: accepted
* Date: 2026-12-07

## Context and Problem Statement

Tailbox must be a small, fast, good-looking email client for Ubuntu (24.04 LTS and newer), with budgets of 300 ms cold start, 50 MB idle RSS and a 15 MB binary. Which language and UI toolkit should we use?

## Considered Options

* Rust with GTK4 (4.14 or newer) and libadwaita (1.5 or newer)
* Python with GTK
* Tauri (Rust backend, web front end)
* Terminal UI

## Decision Outcome

Chosen option: "Rust with GTK4 and libadwaita", because it is native to the GNOME desktop on Ubuntu, meets the memory and startup budgets, and libadwaita provides adaptive layouts, animations (`AdwTimedAnimation`, `AdwSpringAnimation`) and theming for free. The Ubuntu 24.04 versions (GTK 4.14, libadwaita 1.5) are the baseline; newer APIs sit behind runtime version checks.

### Positive Consequences

* Low RAM and fast startup; a single static-ish binary.
* Native look, dark mode and accent colors, motion that respects `gtk-enable-animations`.
* Rust's type system helps keep the core pure and testable.

### Negative Consequences

* GTK code is hard to unit test; mitigated by the thin-UI rule and an explicit coverage exclusion.
* libadwaita API differences between releases need a CI matrix (24.04 and 26.04).

## Pros and Cons of the Options

### Python with GTK

* Good, because development is quick.
* Bad, because of higher RAM use and harder packaging.

### Tauri

* Good, because the UI is flexible.
* Bad, because WebKit is always resident, which breaks the RAM budget.

### Terminal UI

* Good, because it is very light.
* Bad, because it cannot do the real transitions and animations required.
