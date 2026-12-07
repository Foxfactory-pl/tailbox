# 11. html2text by default, WebKit optional

* Status: accepted
* Date: 2026-12-07

## Context and Problem Statement

HTML mail is the norm, but rendering it with a web engine costs RAM (about 100 MB) and raises security and privacy risks (tracking pixels, scripts).

## Considered Options

* Plain text by default via `html2text`; optional sanitized `webkit6` view
* Always render with WebKit

## Decision Outcome

Chosen option: "html2text by default, optional WebKit". The text view prefers `text/plain`, else `html2text` (links as footnotes, simple tables). The WebKit view sits behind the Cargo feature `webkit` and the runtime setting `webkit_view`: HTML is cleaned by `ammonia` first, JavaScript and plugins are off, remote loads are blocked unless allowed, links open externally, and the widget is dropped after 60 s unused. Remote images are blocked with a per-sender allow-list.

### Positive Consequences

* Meets the 50 MB idle budget; safer by default.

### Negative Consequences

* Rich newsletters look plainer unless the user opts in.

## Pros and Cons of the Options

### Always WebKit

* Bad, because WebKit would always be resident, breaking the RAM budget.
