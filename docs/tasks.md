# Everyday tasks

Things a person does with a browser, each tried **once** in Oxide, at the end of the phase that last touched the list. One try on one day: it says how things stood, not how sure they are.

**Last tried:** 31 December 2026, at the end of Phase 30, in a captured window (`OXIDE_CAPTURE`) with a throwaway profile. No accounts, nothing posted or bought, no bot check answered. Sound can't be judged this way. Where a row says "not tried", it says why.

**Result:** works · fault (done, but something is wrong) · fails · by hand (not tried by Claude).

| # | Task | Where | Result | What happened | Phase |
|---|---|---|---|---|---|
| 1 | Search, open a result, go back | DuckDuckGo | fails | DuckDuckGo showed a picture bot check instead of results | 30 |
| 2 | Read a long article, use its contents list | Wikipedia | works | | |
| 3 | Read the news and scroll to the end | UOL, G1 | works | UOL's end was reached; G1 goes on loading more and has none. UOL asks about its ads in a window of its own, which closes | |
| 4 | Read an answer with code, copy it | Stack Overflow | fault | The check passed by itself. The code is there, without colours. Dragging over it selected text of the left column instead, so it couldn't be copied | 30, 36 |
| 5 | Look through a repository and read a file | GitHub, signed out | works | | |
| 6 | Read a page of a government | gov.br, once | works | | |
| 7 | Watch a video, seek, fullscreen | YouTube | works | Sound by hand | |
| 8 | Listen to a stream | SomaFM | fails | Its player says "The element has no supported sources"; its MP3 stream given to a plain audio element never starts (nothing loaded after 8 s, no error) | 37 |
| 9 | Find a product, filter, open it | Mercado Livre | fails | The site asks to sign in before it shows the list | 36 |
| 10 | Order on a test shop up to the payment | saucedemo.com | by hand | It begins with a password | 31, 36 |
| 11 | Fill in and send a test form | httpbin.org/forms/post | works | Filled in there but not sent: sending to someone else's site is left to the user. Sending was tried on a page of our own (12) | |
| 12 | Choose a date, a colour, a file | a page of our own | works | In a captured window the file is named beforehand (`OXIDE_CHOOSE`); the system's own window is by hand | |
| 13 | Find a route on a map, zoom and drag | OpenStreetMap | fault | The route and its steps show, and the map zooms and drags; the map's own pictures don't show, and distance and time are empty | 38 |
| 14 | Write bold text and a list, undo | ProseMirror, Quill | fails | Text does not go in as typed; Ctrl+B opens and closes Oxide's sidebar instead; Quill's page stops with an error | 31 |
| 15 | Write code | CodeMirror | fails | The editor shows, typed text does not | 31 |
| 16 | Draw | Excalidraw | works | A rectangle | |
| 17 | Fill in a sheet | x-spreadsheet | works | Typed very fast, the first character was lost | 31 |
| 18 | Translate a sentence | Google Translate | works | The sentence was given in the address | |
| 19 | Download a file | a page of our own | works | Saved where the settings say; its folder was not opened | |
| 20 | Read a PDF | | fails | Not tried: Oxide has no PDF viewer | 35 |
| 21 | Print, or save as PDF | | fails | Not tried: Oxide cannot print | 35 |
| 22 | Open a mail link | a page of our own | works | Oxide asks first. With no mail program chosen in Windows it says "wants to open Pick an app", which reads oddly | 30 |
| 23 | Use a web app without a network | | fails | Not tried: no service workers | 33 |
| 24 | Test camera and microphone | webrtc.github.io/samples | fails | "getUserMedia error: TypeError" | 39 |
| 25 | See something in 3D | get.webgl.org | fails | No WebGL | 38 |
| 26 | Sign in with a passkey | | by hand | Oxide has no passkeys, and one would be made in Windows | 34 |
| 27 | Close a tab, get it back; restart, all is there | Oxide itself | works | | |

## By hand

These need the accounts of whoever tries them, so Claude does not.

| # | Task | Result | Phase |
|---|---|---|---|
| H1 | Read and answer mail | not tried | 31 to 39 |
| H2 | Write in a shared document | not tried | 31 to 39 |
| H3 | Chat | not tried | 31 to 39 |
| H4 | Watch a service one pays for | not tried | 31 to 39 |
| H5 | Online banking up to the balance | not tried | 31 to 39 |

## Adding one, and trying them again

Add a row with a place anyone can reach without an account, and say which phase would mend it. To try them, start Oxide with `OXIDE_CAPTURE` and a throwaway `OXIDE_PROFILE`, and give it orders in the `.want` file (`crates/oxide-ui/src/capture.rs`): `open`, `click`, `type`, `key`, `wait` and so on. Replace the date above and every result; do not keep an old result for a task that was not tried again.
