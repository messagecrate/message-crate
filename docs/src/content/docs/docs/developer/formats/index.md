---
title: "Converter capabilities"
description: "What each backup converter writes, where it falls short, and links to input-format and mapping pages."
---

These pages are Developer docs (the converter libraries and their field mapping; none has a command line, see [ADR 0001](https://github.com/messagecrate/message-crate/blob/main/docs/adr/0001-no-command-line-except-the-server.md)). Day-to-day Import from a phone backup is in the [User Guide](/docs/user/features/messages/import/).

What each converter writes (and where it falls short). Marks: **yes** / **partial** / **no**.

## Shared model

All converters build a **common message** per conversation (`ConversationDocument`, schema version 18 in [`ir`](https://github.com/messagecrate/message-crate/tree/main/crates/libs/ir)), then project the user-picked format via `FormatSink` in [`ir-format`](https://github.com/messagecrate/message-crate/tree/main/crates/libs/ir-format) (default **JSON**). When packaging is CSV, columns follow [`CSV_HEADERS`](https://github.com/messagecrate/message-crate/blob/main/crates/libs/ir-format/src/write.rs). Across the board:

- The peer is `chat_identifier` — there is **no** dedicated receiver-phone column
- A participant carries its identity and display name and no type: the server works out each identity's type (`phone` / `email` / `other`) from the service and the address on import. The CSV `identity_type` column carries the sender's type as the server works it out
- Direction is `direction` (`incoming` / `outgoing`) — there is **no** `is_from_me` column
- Outgoing rows fill `sender_identity` / `sender_display_name` from owner identity (`owner_identity` / `owner_display_name` columns)
- Vendor leftovers live in `source_fields_json` (not `xml_fields_json`)

## Capabilities

| | GO SMS Pro | SMS Backup & Restore | SMS Backup+ | OpenExtract | iMazing | WhatsApp | iMessage |
|---|---|---|---|---|---|---|---|
| **Output** | Per-conversation CSV / EML / MBOX / JSON(+L) / **XML** | Per-conversation CSV / EML / MBOX / JSON(+L) / **XML** | Per-conversation CSV / EML / MBOX / JSON(+L) / **XML** | Per-conversation CSV / EML / MBOX / JSON(+L) / **XML** | Per-conversation CSV / EML / MBOX / JSON(+L) / **XML** (`__whatsapp` for WA) | Per-conversation CSV / EML / MBOX / JSON(+L) / **XML** (`__whatsapp`) | Per-conversation CSV / EML / MBOX / JSON(+L) / **XML** |
| **Peer phone** (`chat_identifier`) | yes | yes | yes (`name:` and the name when only a name is known) | partial (`name:` and the name if unresolved, `nameless:` for sent rows naming nobody) | partial (`name:` and the name if unresolved) | yes (JID → E.164) | yes (Apple chat id) |
| **Sender phone** (`sender_identity`, incoming) | yes | yes | yes | yes | yes | yes (groups via sender JID) | yes |
| **Names** | yes (`<contactName>` in the XML) | yes (`contact_name` in the XML) | yes (mail headers) | partial (the rows; a name-only conversation has no address) | yes (`Sender Name` on the rows) | yes (`wa.db` via wtsexporter) | yes (AddressBook) |
| **Direction** | yes | yes | yes | yes (`Is From Me` / Direction) | yes (`Type`) | yes (`from_me`) | yes (`is_from_me` in DB) |
| **Groups** | partial (PDU MMS) | yes (MMS) | partial (flat multi-address) | partial (two or more people wrote; no title) | partial (WhatsApp roster weak) | yes (title + sender phones) | yes (full DB roster) |
| **Attachments** | partial (PDU only; XML none) | yes (MMS) | yes (archive pairing heuristic) | no (flag only) | yes | yes (media paths via wtsexporter) | yes |
| **Media modes** (`clone`/`convert`/`compress`) | yes | yes | yes | no | yes | yes | yes (`clone`/`basic`/`full`/`disabled`) |
| **Contacts** | no | no | no | no | no | optional (`wa.db` / `ContactsV2.sqlite`) | optional (AddressBook database) |
| **Owner phone** (Import form) | required | required | required (+ owner email) | no | no | required (Android); optional (iPhone) | no |

Every converter takes names from the backup itself.
The **Contacts** row lists the only contacts files a converter reads: the WhatsApp contacts database and the Apple Messages AddressBook.
No converter reads a vCard (`.vcf`) or a vendor's contacts CSV.
Names from outside the backup come from the address book, Message Crate's own CSV that the server loads.
The rule CONTACT-27, "The address book is a file for editing contacts, not a source of them", in the [contacts rules](https://github.com/messagecrate/message-crate/blob/main/docs/architecture/rules/contacts-identities-and-messages.md#contact-27-the-address-book-is-a-file-for-editing-contacts-not-a-source-of-them) gives the reason.

## Deficiencies

| Exporter | Main gaps |
|---|---|
| **GO SMS Pro** | MMS as WAP-209 `.pdu` files; many empty stub PDUs; SMS attachments not in XML |
| **SMS Backup & Restore** | Call logs ignored; drafts / failed / queued skipped; encrypted ZIP not supported (unlock first) |
| **SMS Backup+** | Offline `.eml` only (no IMAP); call-log and WhatsApp mails skipped; archive attachment→message pairing is guesswork; a peer known only by name gets a conversation of its own; a mail naming nobody is skipped and counted as a parse error |
| **OpenExtract** | No media extraction; a group is known only from two or more people writing in it, so one where only one other person wrote is read as one-to-one; thin source format; a conversation the export names by a person's name only is matched to a contact by that name on import, or stays Unknown |
| **iMazing** | Reactions keep their emoji and not who reacted, replies are linked by the quoted date within the conversation, and an edit keeps its time and not its earlier text; WhatsApp groups lack full roster; naive dates are read in the zone chosen in the Import form's **Time zone of the messages** field |
| **WhatsApp** | Requires the external `wtsexporter`, which the desktop app downloads into its Tools Directory; a one-to-one conversation whose JID is not a phone number (an `@lid` id) keeps the raw id, written as its participant, which the server types `other`; Status updates (`status@broadcast`) and Channel posts (`@newsletter`) are skipped and counted as `skipped_status_updates` and `skipped_channel_posts`; a row `wtsexporter` has no text for ("Unsupported WhatsApp internal message.") is skipped and counted as `skipped_internal_messages`; reads only the JSON of Message Crate's fork, `messagecrate/WhatsApp-Chat-Exporter` (`sender_jid`, `sender_lid`, `sender_contact_name`, `sender_push_name` on each message, `members` on each chat), and refuses one without them; a sender's number comes only from a `sender_jid` that is a phone id, so a sender under an `@lid` id the backup cannot map is written under that id, which the server types `other`; a group's participants are its `members` less the owner, plus each sender who is not a member |
| **iMessage** (`imessage-ir-exporter`) | No WhatsApp; reads the database through the separate `imessage-reader` program (GPL, shipped beside the app) because `imessage-database` is GPL and the app is not; needs Mac/`chat.db` or iOS backup; no TXT/HTML |

## Other dimensions

| | GO SMS Pro | SMS Backup & Restore | SMS Backup+ | OpenExtract | iMazing | WhatsApp | iMessage |
|---|---|---|---|---|---|---|---|
| **WhatsApp** | no | no | no | no | yes (CSV) | yes (native DB) | no |
| **Discord** | no | no | no | no | no | no | no |
| **Signal** | no | no | no | no | no | no | no |
| **Telegram** | no | no | no | no | no | no | no |
| **Slack** | no | no | no | no | no | no | no |
| **`participants_json`** | yes (unified CSV) | yes | yes | yes | yes | yes | yes |
| **Reactions / tapbacks** | no | no | no | no | each message's `reactions`, the reactor by display name only | each message's `reactions` (`reactions_json` in CSV), each under the reactor's WhatsApp id | each message's `reactions` (`reactions_json` in CSV) |
| **Deleted in the source app / Unsent** | no | no | no | no | each message's `deletion`, Deleted in the source app only | no | each message's `deletion` (`deletion` in CSV) |
| **Edits / replies** | no | no | no | no | one earlier version in `edits` with its time and no text / each message's `reply_to`, linked by the quoted date within the conversation | each message's `reply_to` (`is_reply` / `reply_to_guid` in CSV) | each message's earlier versions in `edits` (`earlier_versions_json` in CSV) / each message's `reply_to` (`is_reply` / `reply_to_guid` / `reply_to_part` in CSV) |
| **Source extras** | `pdu_*` (in `source_fields_json`) | `subject`, `message_kind`, `source_fields_json` | `smssync_id`, `eml_path` (in `source_fields_json`) | `source_kind`, `has_attachments` (in `source_fields_json`) | vendor cols (in `source_fields_json`) | `jid` / `key_id` / `group_action_jid` (in `source_fields_json`) | `parts_json`, `app_json`, … |
| **Timezone** | XML/PDU epoch | XML epoch | EML dates | vendor `Date` | naive, zone from the Import form | epoch from wtsexporter | DB epoch + offset |
| **Skip diagnostics** | `skipped_*.csv` (invalid address, empty PDU, no party) plus run summary counters | run summary counters | run summary counters | unresolved phone count | run summary counters | run summary counters | run summary counters |

### WhatsApp group events

A group event (a member joined or left, the group was renamed or its picture changed) carries the text the fork of WhatsApp Chat Exporter writes in `group_action`, such as "Ada joined the group". The converter writes such a message with `message_kind` `announcement` and that text as its `text`, the shape an Apple Messages group announcement takes, so the server marks it as an announcement.

Its sender is the member who acted, by the same rules as any group message's sender. `group_action_jid`, the id of the member the text names, is kept in `source.fields`. The fork writes `group_action` only for the kinds of event the backup states, and `null` for any other kind. An event of another kind has no `group_action` text. It is written as any other message, with its text built from `data` and `caption` as for any message.

Discord, Signal, Telegram, and Slack are recognized services in the shared model (each a value of `Transport`), but no exporter parses those backup sources yet — they are future sources, listed as **no** until an exporter lands.

## Technical docs

| Exporter | Mapping / design |
|---|---|
| GO SMS Pro | [Import mapping](/docs/developer/formats/go-sms-pro/mapping/) |
| SMS Backup & Restore | [Input format](/docs/developer/formats/sms-backup-restore/input/) · [Import mapping](/docs/developer/formats/sms-backup-restore/mapping/) |
| SMS Backup+ | [Format](/docs/developer/formats/sms-backup-plus/format/) · [Import mapping](/docs/developer/formats/sms-backup-plus/mapping/) |
| OpenExtract | Parser notes live with the crate |
| iMazing | [Input format](/docs/developer/formats/imazing/input/) · [Design](/docs/developer/formats/imazing/design/) |
| WhatsApp | [Import methods](/docs/user/import-sources/whatsapp/) |
| iMessage | [Back up an iPhone](/docs/user/your-messages/back-up-an-iphone/) |

**Common message:** end-user [export structure](/docs/developer/reference/export-structure/); schema [common message architecture](/docs/developer/architecture/common-message/). All exporters parse to `ConversationDocument` then project via `ir_format::FormatSink` (per-conversation JSON/JSONL/CSV/EML/MBOX, or one SyncTech `smses.xml` as the XML format). Output formats: [mail archives](/docs/developer/formats/mail-archive/) and [SMS Backup & Restore XML](/docs/developer/formats/sms-backup-restore-xml/). Attachment modes (none / copy / convert / compress) and obfuscate apply through `FormatSink` for every format.

**Convert:** [`reexport`](/docs/developer/formats/convert/) converts an existing Message Crate output directory to another format, detecting the input format from the directory. Export uses it for any format other than JSON Lines. Not a vendor backup source.
