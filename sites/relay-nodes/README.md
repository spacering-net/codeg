# Files the official relay nodes serve

The official relay nodes' Caddy serves `.well-known/apple-app-site-association`
from here for every region's own domain, `<region>.relay.codeg.app`, at
`https://<region>.relay.codeg.app/.well-known/apple-app-site-association`
with `Content-Type: application/json` (no redirect: Apple's CDN does not follow
one). It is not part of the relay binary: self-hosted relays have no use for it.

## Why

A computer's relay pairing code is a link to its own subdomain,
`https://<hostId>.<region>.relay.codeg.app/?hl=…#pair=…`. Scanned with the
iPhone's Camera app (or tapped), it opens the Codeg app, which adds the computer
as if its own scanner had read the code. The app claims `*.<region>.relay.codeg.app`
and `<region>.relay.codeg.app` (its associated domains, written by
`src-tauri/apps/codeg-mobile/plugins/codeg-native/build.rs`); for the wildcard,
Apple reads the association from `<region>.relay.codeg.app`. Only links whose
fragment starts with `pair=` open the app: visiting the relay's page in a browser
keeps working. A new region needs this file served there and a release of the app
that lists the region.

## Other domains, and Android

The system opens an app only for domains named in the app when it was built, so
a scanned code of any other relay (self-hosted, or a SpaceRing region under
another domain) opens the relay's page in the browser. On a phone that page has
an "Open in the Codeg app" button: it hands the pairing link over through
`https://codeg.app/add`, which the app claims on iOS and Android.

## No assetlinks.json

Android's App Links cannot match the fragment (before Android 15), so claiming
the relay's subdomains would take every visit of the relay's page away from the
browser. On Android the app claims only `https://codeg.app/add` (direct-access
invitations, and the pairing links the relay's page hands over,
`sites/codeg-app`).

## The push gateway

`push/` holds what the nodes need to run `codeg-push` (`push.codeg.app`) next
to the relay: the compose file, the Caddy sites and the operator's guide
([push/README.md](push/README.md)).
