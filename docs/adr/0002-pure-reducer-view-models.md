# 2. Pure reducer and view-models

* Status: accepted
* Date: 2026-12-07

## Context and Problem Statement

We need a UI architecture where nearly all logic is testable without a display, so the unit suite stays under 5 s with 90 % coverage. How should application state and UI be structured?

## Considered Options

* Hand-rolled pure reducer plus view-models, with Blueprint templates
* Relm4

## Decision Outcome

Chosen option: "Hand-rolled pure reducer plus view-models, with Blueprint templates". `reduce(state, action) -> (state, Vec<Effect>)` is a pure function in `tailbox-core`. View-models map `AppState` to display data and expose `glib::Properties`; widgets only bind to them and forward intents as `Action`s.

### Positive Consequences

* Logic tests run in microseconds with no GTK.
* No framework lock-in; the core does not know about GTK at all.
* Side effects are explicit data (`Effect`), easy to assert on.

### Negative Consequences

* More boilerplate (binding code) than a component framework.
* We maintain the glue ourselves.

## Pros and Cons of the Options

### Relm4

* Good, because it is a nice, productive framework.
* Bad, because it couples state to its component model, which is harder to test and creates lock-in.
