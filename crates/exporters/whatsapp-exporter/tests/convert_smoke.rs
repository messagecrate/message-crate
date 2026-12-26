use crate::emit::{ConvertExportArgs, convert_export};
use message_crate_core::testutil::assert_jsonl_resumes;
use message_crate_core::{ConvertRun, OutputFormat};
use std::fs;
use std::path::PathBuf;

#[test]
fn convert_fixture_json_one_to_one_and_group() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/result.json");
    assert!(fixture.is_file(), "missing {}", fixture.display());

    let tmp = tempfile::tempdir().expect("tempdir");
    let report = convert_export(ConvertExportArgs {
        json_path: &fixture,
        output: tmp.path(),
        media_search_roots: &[],
        owner_identity: None,
        backup_taken_at_unix_ms: None,
        convert_run: ConvertRun {
            output_format: OutputFormat::Csv,
            ..ConvertRun::default()
        },
    })
    .expect("convert");

    assert_eq!(report.conversations, 2);
    assert_eq!(report.messages, 4);
    assert_eq!(report.sent, 2);
    assert_eq!(report.received, 2);

    let one_to_one = tmp.path().join("+15555550122__whatsapp.csv");
    assert!(one_to_one.is_file(), "missing {}", one_to_one.display());
    let body = fs::read_to_string(&one_to_one).expect("read one-to-one");
    assert!(body.contains("chat_identifier"));
    assert!(body.contains("whatsapp"));
    assert!(body.contains("Hello from Sam"));
    assert!(body.contains("WhatsApp Chat Exporter"));

    let group = tmp.path().join("Family_Chat__whatsapp.csv");
    assert!(group.is_file(), "missing {}", group.display());
    let gbody = fs::read_to_string(&group).expect("read group");
    assert!(gbody.contains("group"));
    assert!(gbody.contains("Family Chat"));
    assert!(gbody.contains("+15555550133") || gbody.contains("15555550133"));
}

#[test]
fn copies_ios_style_media_true_data_paths() {
    let media_root = tempfile::tempdir().expect("media root");
    let media_base = "AppDomainGroup-group.net.whatsapp.WhatsApp.shared";
    let rel = "Message/Media/chat/a/b/photo.jpg";
    let src = media_root.path().join(media_base).join(rel);
    fs::create_dir_all(src.parent().unwrap()).expect("mkdir");
    fs::write(&src, b"fake-jpeg").expect("write media");

    let json = serde_json::json!({
        "15555550167@s.whatsapp.net": {
            "name": "Media Peer",
            "type": "ios",
            "media_base": format!("{media_base}/"),
            "members": null, "messages": {
                "M1": {
                    "from_me": false,
                    "timestamp": 1609459200,
                    "time": "00:00",
                    "key_id": "M1",
                    "data": rel,
                    "sender": null,
                    "media": true,
                    "mime": "image/jpeg",
                    "caption": "look at this",
                    "sticker": false,
                    "reply": null,
                    "reactions": {},
                    "sender_jid": null,
                    "sender_lid": null,
                    "sender_contact_name": null,
                    "sender_push_name": null
                }
            }
        }
    });
    let json_path = media_root.path().join("result.json");
    fs::write(&json_path, json.to_string()).expect("write json");

    let out = tempfile::tempdir().expect("out");
    let report = convert_export(ConvertExportArgs {
        json_path: &json_path,
        output: out.path(),
        media_search_roots: &[media_root.path().to_path_buf()],
        owner_identity: None,
        backup_taken_at_unix_ms: None,
        convert_run: ConvertRun {
            output_format: OutputFormat::Csv,
            ..ConvertRun::default()
        },
    })
    .expect("convert");

    assert_eq!(report.attachments_saved, 1);
    assert_eq!(report.extra(message_crate_core::ATTACHMENTS_MISSING), 0);
    let csv = out.path().join("+15555550167__whatsapp.csv");
    let body = fs::read_to_string(&csv).expect("csv");
    assert!(body.contains("look at this"));
    assert!(
        !body.contains(rel),
        "media path must not become message text"
    );
    assert!(body.contains("attachments/"));
    let attachments_dir = out.path().join("attachments");
    let files: Vec<_> = fs::read_dir(&attachments_dir)
        .expect("attachments dir")
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(files.len(), 1);
    assert_eq!(fs::read(&files[0]).unwrap(), b"fake-jpeg");
}

#[test]
fn jsonl_drains_the_write_queue_and_a_second_run_resumes_it() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/result.json");
    let tmp = tempfile::tempdir().expect("tempdir");
    let report = assert_jsonl_resumes(tmp.path(), |resume| {
        convert_export(ConvertExportArgs {
            json_path: &fixture,
            output: tmp.path(),
            media_search_roots: &[],
            owner_identity: None,
            backup_taken_at_unix_ms: None,
            convert_run: ConvertRun {
                output_format: OutputFormat::Jsonl,
                resume,
                ..ConvertRun::default()
            },
        })
    });
    assert_eq!(report.conversations, 2, "one one-to-one chat and one group");
}

/// Convert `json` into a JSON export and read each conversation back,
/// keyed by chat identifier.
fn convert_to_documents(
    json: &serde_json::Value,
) -> (
    message_crate_core::ExportReport,
    std::collections::BTreeMap<String, ir::ConversationDocument>,
) {
    convert_with_owner(json, None)
}

/// [`convert_to_documents`], with the owner's number as the run knows it.
fn convert_with_owner(
    json: &serde_json::Value,
    owner_identity: Option<&str>,
) -> (
    message_crate_core::ExportReport,
    std::collections::BTreeMap<String, ir::ConversationDocument>,
) {
    let dir = tempfile::tempdir().expect("tempdir");
    let json_path = dir.path().join("result.json");
    fs::write(&json_path, json.to_string()).expect("write json");
    let out = dir.path().join("out");
    let report = convert_export(ConvertExportArgs {
        json_path: &json_path,
        output: &out,
        media_search_roots: &[dir.path().to_path_buf()],
        owner_identity: owner_identity.map(str::to_string),
        backup_taken_at_unix_ms: None,
        convert_run: ConvertRun::default(),
    })
    .expect("convert");
    let documents = fs::read_dir(&out)
        .expect("out")
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .map(|path| ir_format::read_conversation_json(&path).expect("read back"))
        .map(|document| (document.conversation.chat_identifier.clone(), document))
        .collect();
    (report, documents)
}

/// One wtsexporter message row with the fields every row carries.
fn row(key_id: &str, timestamp: serde_json::Value, data: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "from_me": false,
        "timestamp": timestamp,
        "key_id": key_id,
        "data": data,
        "sender": null,
        "media": false,
        "mime": null,
        "caption": null,
        "sticker": false,
        "reply": null,
        "reactions": {},
        "sender_jid": null,
        "sender_lid": null,
        "sender_contact_name": null,
        "sender_push_name": null
    })
}

/// Each message keeps its exact time, whether wtsexporter wrote seconds or
/// milliseconds, and a time no calendar can hold is skipped. Two messages
/// sent in the same second with the same text are two messages, told
/// apart by their `key_id`.
#[test]
fn messages_keep_their_time_and_their_identity() {
    let mut ok_twice = row("K2", 1_609_459_300.into(), "ok".into());
    ok_twice["from_me"] = true.into();
    let mut ok_again = ok_twice.clone();
    ok_again["key_id"] = "K3".into();
    let json = serde_json::json!({
        "15555550122@s.whatsapp.net": {
            "name": "Sam Example",
            "members": null, "messages": {
                "K1": row("K1", 1_609_459_200.into(), "Hello".into()),
                "K2": ok_twice,
                "K3": ok_again,
                "K4": row("K4", 1_609_459_400_123_i64.into(), "in milliseconds".into()),
                "K5": row("K5", 1e18.into(), "never".into()),
                // The largest stamp read as seconds, in 2286.
                "K6": row("K6", 9_999_999_999_i64.into(), "last second".into()),
            }
        }
    });

    let (report, documents) = convert_to_documents(&json);
    assert_eq!(report.skipped_invalid_date, 1);
    let document = &documents["+15555550122"];
    let times: Vec<(i64, &str)> = document
        .messages
        .iter()
        .map(|m| (m.timestamp_unix_ms, m.text.as_str()))
        .collect();
    assert_eq!(
        times,
        vec![
            (1_609_459_200_000, "Hello"),
            (1_609_459_300_000, "ok"),
            (1_609_459_300_000, "ok"),
            (1_609_459_400_123, "in milliseconds"),
            (9_999_999_999_000, "last second"),
        ]
    );
    // WhatsApp stores milliseconds, and the seconds wtsexporter writes carry
    // them as a fraction, so every time has milliseconds, whole or not.
    assert!(
        document
            .messages
            .iter()
            .all(|m| m.time_precision == ir::TimePrecision::Milliseconds),
        "{:?}",
        document
            .messages
            .iter()
            .map(|m| m.time_precision)
            .collect::<Vec<_>>()
    );
    assert_ne!(
        document.messages[1].guid, document.messages[2].guid,
        "the same text in the same second is two messages"
    );
}

/// `tests/fixtures/senders.json`, converted with the owner `+15555550100`,
/// keyed by chat identifier.
fn senders_fixture() -> std::collections::BTreeMap<String, ir::ConversationDocument> {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/senders.json");
    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&fixture).expect("read fixture"))
            .expect("parse fixture");
    convert_with_owner(&json, Some("+15555550100")).1
}

/// Each participant as (identity, name).
fn roster(document: &ir::ConversationDocument) -> Vec<(Option<&str>, Option<&str>)> {
    document
        .conversation
        .participants
        .iter()
        .map(|p| (p.identity.as_deref(), p.display_name.as_deref()))
        .collect()
}

/// The message in `document` whose text is `text`, as (sender identity, sender
/// name).
fn sender_of<'a>(
    document: &'a ir::ConversationDocument,
    text: &str,
) -> (Option<&'a str>, Option<&'a str>) {
    let message = message_of(document, text);
    (
        message.sender.identity.as_deref(),
        message.sender.display_name.as_deref(),
    )
}

/// A group sender's number comes only from a `sender_jid` that is a phone
/// id, and `sender` is never read as a number: its 15 digits on a message
/// from an `@lid` id are not a phone number. The name is the first of
/// `sender_contact_name`, `sender` when it is a name, and
/// `sender_push_name`. A sender whose `sender_jid` is still an `@lid` id
/// has no number, and is written under that id (#1092), so
/// a sender with no name keeps their sender.
#[test]
fn a_group_sender_has_the_number_of_a_phone_id_and_the_first_name_present() {
    let documents = senders_fixture();
    let club = &documents["120363042222222222@g.us"];

    assert_eq!(
        sender_of(club, "From a member with a contact name"),
        (Some("+15555550133"), Some("Ada Lovelace")),
        "the contact name comes before sender and the push name"
    );
    assert_eq!(
        sender_of(club, "From someone who is not a member"),
        (Some("+15555550155"), Some("Cy")),
        "digits in sender are not a name, so the push name is"
    );
    assert_eq!(
        sender_of(club, "From an @lid id the backup maps to a phone id"),
        (Some("+15555550166"), None),
        "the phone id behind an @lid id gives the number, and the lid digits in sender give none"
    );
    assert_eq!(
        sender_of(club, "From an @lid id the backup cannot map"),
        (Some("123456789012345@lid"), Some("Lid Person")),
        "an @lid id is no phone number"
    );
    assert_eq!(
        sender_of(club, "From an @lid id with no name"),
        (Some("555555555555555@lid"), None)
    );
    assert_eq!(
        sender_of(club, "From a sender named in sender"),
        (Some("+15555550177"), Some("Dee")),
        "a name in sender comes before the push name"
    );
    assert_eq!(
        sender_of(club, "From nobody the backup names"),
        (None, None)
    );
}

/// A group has one participant per member, with a number and a name where
/// the JSON has them, a member who never wrote included. Each sender who is
/// not a member is added. The owner's own member entry is left out, because
/// the owner is never a participant of their own conversation.
#[test]
fn a_group_has_its_members_and_its_other_senders_as_participants() {
    let documents = senders_fixture();
    let club = &documents["120363042222222222@g.us"];
    assert_eq!(
        roster(club),
        vec![
            (Some("+15555550133"), Some("Ada Lovelace")),
            (Some("+15555550144"), Some("Benny")),
            (Some("123456789012345@lid"), Some("Lid Person")),
            (Some("+15555550155"), Some("Cy")),
            (Some("+15555550166"), None),
            (Some("+15555550177"), Some("Dee")),
            (Some("555555555555555@lid"), None),
            // Another person with the same name stays another participant.
            (Some("666666666666666@lid"), Some("Lid Person")),
        ]
    );
}

/// A group whose `members` is `null` had no member table to read, so its
/// senders are all its participants.
#[test]
fn a_group_with_no_member_table_has_its_senders_as_participants() {
    let documents = senders_fixture();
    assert_eq!(
        roster(&documents["120363042333333333@g.us"]),
        vec![(Some("+15555550188"), Some("Ed Example"))]
    );
}

/// A one-to-one conversation's participant and the sender of its incoming
/// messages is the peer, named by its WhatsApp chat.
#[test]
fn a_one_to_one_participant_has_the_chat_name() {
    let documents = senders_fixture();
    let sam = &documents["+15555550122"];
    assert_eq!(
        roster(sam),
        vec![(Some("+15555550122"), Some("Sam Example"))]
    );
    assert_eq!(
        sender_of(sam, "Hello from Sam"),
        (Some("+15555550122"), Some("Sam Example"))
    );
}

/// A row with a time no calendar can hold is dropped whole, so its sender
/// doesn't join the group's participants either.
#[test]
fn a_dropped_row_adds_no_participant() {
    let mut kept = row("G1", 1_609_632_000.into(), "Group hello".into());
    kept["sender_jid"] = "15555550133@s.whatsapp.net".into();
    let mut dropped = row("G2", 1e18.into(), "never".into());
    dropped["sender_jid"] = "15555550144@s.whatsapp.net".into();
    let json = serde_json::json!({
        "120363042111111111@g.us": {
            "name": "Family Chat",
            "members": null, "messages": { "G1": kept, "G2": dropped }
        }
    });

    let (_, documents) = convert_to_documents(&json);
    let identities: Vec<_> = roster(&documents["120363042111111111@g.us"])
        .into_iter()
        .map(|(identity, _)| identity)
        .collect();
    assert_eq!(identities, vec![Some("+15555550133")]);
}

/// A `result.json` from upstream WhatsApp Chat Exporter has no sender ids,
/// names or group members, and is refused with a message that names the
/// fork, rather than read the old way. A file that lacks only `members`, or
/// only one sender field, is refused the same way.
#[test]
fn a_json_without_the_forks_fields_is_refused() {
    let mut upstream_row = row("K1", 1_609_459_200.into(), "Hello".into());
    for field in [
        "sender_jid",
        "sender_lid",
        "sender_contact_name",
        "sender_push_name",
    ] {
        upstream_row.as_object_mut().unwrap().remove(field);
    }
    let mut no_push_name = row("K1", 1_609_459_200.into(), "Hello".into());
    no_push_name
        .as_object_mut()
        .unwrap()
        .remove("sender_push_name");
    let cases = [
        serde_json::json!({
            "15555550122@s.whatsapp.net": { "name": "Sam", "messages": { "K1": upstream_row } }
        }),
        serde_json::json!({
            "15555550122@s.whatsapp.net": {
                "name": "Sam",
                "messages": { "K1": row("K1", 1_609_459_200.into(), "Hello".into()) }
            }
        }),
        serde_json::json!({
            "15555550122@s.whatsapp.net": {
                "name": "Sam", "members": null, "messages": { "K1": no_push_name }
            }
        }),
    ];
    for json in cases {
        let dir = tempfile::tempdir().expect("tempdir");
        let json_path = dir.path().join("result.json");
        fs::write(&json_path, json.to_string()).expect("write json");
        let err = convert_export(ConvertExportArgs {
            json_path: &json_path,
            output: &dir.path().join("out"),
            media_search_roots: &[],
            owner_identity: None,
            backup_taken_at_unix_ms: None,
            convert_run: ConvertRun::default(),
        })
        .expect_err("refused");
        let text = format!("{err:#}");
        assert!(
            text.contains("messagecrate/WhatsApp-Chat-Exporter"),
            "{json}: {text}"
        );
    }
}

/// A number or a boolean in `data` is the message's text, a caption the
/// text doesn't already hold is added below it, and the text wtsexporter
/// writes for media that was not in the backup is neither text nor an
/// attachment.
#[test]
fn a_body_that_is_not_a_string_is_kept_and_missing_media_is_dropped() {
    let mut missing_flag = row("K3", 1_609_459_202.into(), "The media is missing".into());
    missing_flag["media"] = true.into();
    let mut missing_path = row("K4", 1_609_459_203.into(), "caption".into());
    missing_path["media"] = "The media is missing".into();
    let mut captioned = row("K5", 1_609_459_204.into(), "Look".into());
    captioned["caption"] = "the view".into();
    let mut caption_in_text = row("K6", 1_609_459_205.into(), "Look at the view".into());
    caption_in_text["caption"] = "the view".into();
    let json = serde_json::json!({
        "15555550122@s.whatsapp.net": {
            "name": "Sam Example",
            "members": null, "messages": {
                "K1": row("K1", 1_609_459_200.into(), 42.into()),
                "K2": row("K2", 1_609_459_201.into(), true.into()),
                "K3": missing_flag,
                "K4": missing_path,
                "K5": captioned,
                "K6": caption_in_text,
            }
        }
    });

    let (report, documents) = convert_to_documents(&json);
    let messages = &documents["+15555550122"].messages;
    let texts: Vec<&str> = messages.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(
        texts,
        vec![
            "42",
            "true",
            "",
            "caption",
            "Look\nthe view",
            "Look at the view"
        ]
    );
    assert!(messages.iter().all(|m| m.attachments.is_empty()));
    assert_eq!(report.extra(message_crate_core::ATTACHMENTS_MISSING), 0);
}

/// Older dumps put the media path straight in `media` rather than setting
/// `media: true` and putting it in `data`; the file is copied all the same.
#[test]
fn a_media_path_in_the_media_field_is_copied() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join("photo.jpg"), b"fake-jpeg").expect("write media");
    let mut photo = row("K1", 1_609_459_200.into(), serde_json::Value::Null);
    photo["media"] = "photo.jpg".into();
    let json = serde_json::json!({
        "15555550122@s.whatsapp.net": { "name": "Sam Example", "members": null, "messages": { "K1": photo } }
    });
    let json_path = dir.path().join("result.json");
    fs::write(&json_path, json.to_string()).expect("write json");

    let out = dir.path().join("out");
    let report = convert_export(ConvertExportArgs {
        json_path: &json_path,
        output: &out,
        media_search_roots: &[dir.path().to_path_buf()],
        owner_identity: None,
        backup_taken_at_unix_ms: None,
        convert_run: ConvertRun {
            output_format: OutputFormat::Csv,
            ..ConvertRun::default()
        },
    })
    .expect("convert");
    assert_eq!(report.attachments_saved, 1);
}

/// A photo-only message, as wtsexporter writes it, with its file at
/// `photo.jpg` under the conversion's search root.
fn photo_only_chat() -> serde_json::Value {
    let mut photo = row("K1", 1_609_459_200.into(), "photo.jpg".into());
    photo["media"] = true.into();
    photo["mime"] = "image/jpeg".into();
    serde_json::json!({
        "15555550122@s.whatsapp.net": { "name": "Sam Example", "members": null, "messages": { "K1": photo } }
    })
}

/// Ingest gives a media file it found no size, so the progress byte total,
/// and the headroom check made from the same sizes, count each media file
/// by its size on disk (#3057). With two files, the total sent after the
/// first is copied already holds the second.
#[test]
fn media_files_count_their_size_on_disk_in_the_byte_total() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join("photo.jpg"), vec![0u8; 1234]).expect("write media");
    fs::write(dir.path().join("video.mp4"), vec![0u8; 1000]).expect("write media");
    let mut chat = photo_only_chat();
    let mut video = row("K2", 1_609_459_201.into(), "video.mp4".into());
    video["media"] = true.into();
    video["mime"] = "video/mp4".into();
    chat["15555550122@s.whatsapp.net"]["messages"]["K2"] = video;
    let json_path = dir.path().join("result.json");
    fs::write(&json_path, chat.to_string()).expect("write json");
    let (progress, totals) = message_crate_core::testutil::attachment_totals();
    let mut convert_run = ConvertRun::default();
    convert_run.transforms.progress = progress;
    convert_export(ConvertExportArgs {
        json_path: &json_path,
        output: &dir.path().join("out"),
        media_search_roots: &[dir.path().to_path_buf()],
        owner_identity: None,
        backup_taken_at_unix_ms: None,
        convert_run,
    })
    .expect("convert");
    let totals = totals.lock().unwrap();
    assert!(!totals.is_empty(), "no attachment progress was sent");
    assert!(
        totals
            .iter()
            .all(|&(_, _, bytes_total)| bytes_total == 2234),
        "{totals:?}"
    );
}

/// The one attachment of [`photo_only_chat`] after a conversion from `dir`,
/// where WhatsApp recorded 2048 bytes for the photo.
fn photo_recorded_as_2048_bytes(dir: &std::path::Path, convert_run: ConvertRun) -> ir::Attachment {
    let mut chat = photo_only_chat();
    chat["15555550122@s.whatsapp.net"]["messages"]["K1"]["file_size"] = 2048.into();
    let json_path = dir.join("result.json");
    fs::write(&json_path, chat.to_string()).expect("write json");
    let out = dir.join("out");
    convert_export(ConvertExportArgs {
        json_path: &json_path,
        output: &out,
        media_search_roots: &[dir.to_path_buf()],
        owner_identity: None,
        backup_taken_at_unix_ms: None,
        convert_run,
    })
    .expect("convert");
    let document = ir_format::read_conversation_json(&out.join("+15555550122__whatsapp.json"))
        .expect("read back");
    document.messages[0].attachments[0].clone()
}

/// A media file that is not in the backup has nothing on disk to measure,
/// so its attachment has the size WhatsApp recorded, which the fork writes
/// as `file_size`. Without it a missing photo has no size at all.
#[test]
fn a_media_file_not_found_has_the_size_whatsapp_recorded() {
    let dir = tempfile::tempdir().expect("tempdir");
    let attachment = photo_recorded_as_2048_bytes(dir.path(), ConvertRun::default());
    assert_eq!(attachment.missing_reason.as_deref(), Some("file_missing"));
    assert_eq!(attachment.size_bytes, Some(2048));
}

/// A run that copies no attachment files measures none, so each attachment
/// has the size WhatsApp recorded, whether or not its file is in the backup.
#[test]
fn a_media_file_not_copied_has_the_size_whatsapp_recorded() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join("photo.jpg"), b"fake-jpeg").expect("write media");
    let attachment = photo_recorded_as_2048_bytes(
        dir.path(),
        ConvertRun {
            transforms: message_crate_core::ExportTransforms {
                files: message_crate_core::AttachmentFiles::Skip,
                ..message_crate_core::ExportTransforms::none()
            },
            ..ConvertRun::default()
        },
    );
    assert_eq!(attachment.missing_reason.as_deref(), Some("not_copied"));
    assert_eq!(attachment.size_bytes, Some(2048));
}

/// A media file that is copied has the size of the file copied, not the
/// size WhatsApp recorded: the file on disk is what the import holds.
#[test]
fn a_media_file_copied_has_its_size_on_disk() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join("photo.jpg"), b"fake-jpeg").expect("write media");
    let attachment = photo_recorded_as_2048_bytes(dir.path(), ConvertRun::default());
    assert_eq!(attachment.missing_reason, None);
    assert_eq!(attachment.size_bytes, Some(9));
}

/// A media file that is not found stays on the message, marked
/// `file_missing`, so a photo-only message does not become an empty one.
/// Finding the file later gives the message the same GUID, so a second
/// import with the media in place lands on the same message.
#[test]
fn a_media_file_not_found_is_kept_as_file_missing_and_the_guid_does_not_change() {
    let (report, documents) = convert_to_documents(&photo_only_chat());
    let missing = &documents["+15555550122"].messages[0];
    assert_eq!(missing.attachments.len(), 1);
    assert_eq!(
        missing.attachments[0].missing_reason.as_deref(),
        Some("file_missing")
    );
    assert_eq!(
        missing.attachments[0].original_name.as_deref(),
        Some("photo.jpg")
    );
    assert_eq!(report.extra(message_crate_core::ATTACHMENTS_MISSING), 1);

    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join("photo.jpg"), b"fake-jpeg").expect("write media");
    let json_path = dir.path().join("result.json");
    fs::write(&json_path, photo_only_chat().to_string()).expect("write json");
    let out = dir.path().join("out");
    let report = convert_export(ConvertExportArgs {
        json_path: &json_path,
        output: &out,
        media_search_roots: &[dir.path().to_path_buf()],
        owner_identity: None,
        backup_taken_at_unix_ms: None,
        convert_run: ConvertRun::default(),
    })
    .expect("convert");
    assert_eq!(report.attachments_saved, 1);
    let found = ir_format::read_conversation_json(&out.join("+15555550122__whatsapp.json"))
        .expect("read back");
    let found = &found.messages[0];
    assert_eq!(found.attachments[0].missing_reason, None);
    assert_eq!(found.guid, missing.guid);
}

/// A one-to-one conversation keyed by an internal `@lid` id has no phone number to
/// write. Its one participant is the raw id, which the server types `other`
/// because WhatsApp carries no email address (#1141, #1933).
#[test]
fn a_lid_chat_has_its_id_as_its_participant() {
    let json = serde_json::json!({
        "123456@lid": {
            "name": "Lid Peer",
            "members": null, "messages": { "L1": row("L1", 1_609_459_200.into(), "Hello".into()) }
        }
    });

    let (_, documents) = convert_to_documents(&json);
    let document = &documents["123456@lid"];
    let participants: Vec<_> = document
        .conversation
        .participants
        .iter()
        .map(|p| p.identity.as_deref())
        .collect();
    assert_eq!(participants, vec![Some("123456@lid")]);
    assert_eq!(
        document.messages[0].sender.identity.as_deref(),
        Some("123456@lid")
    );
}

/// Status updates (`status@broadcast`) and Channel posts (`@newsletter`) are
/// not conversations, so neither is written. Each skipped message is counted
/// in the run summary, so none is dropped silently (#1141).
#[test]
fn status_updates_and_channel_posts_are_skipped_and_counted() {
    let json = serde_json::json!({
        "status@broadcast": {
            "name": null,
            "members": null, "messages": {
                "S1": row("S1", 1_609_459_200.into(), "my status".into()),
                "S2": row("S2", 1_609_459_201.into(), "another status".into()),
            }
        },
        "120363000000000001@newsletter": {
            "name": "A Channel",
            "members": null, "messages": { "N1": row("N1", 1_609_459_200.into(), "a post".into()) }
        },
        "15555550122@s.whatsapp.net": {
            "name": "Sam Example",
            "members": null, "messages": { "K1": row("K1", 1_609_459_200.into(), "Hello".into()) }
        }
    });

    let (report, documents) = convert_to_documents(&json);
    assert_eq!(documents.keys().collect::<Vec<_>>(), vec!["+15555550122"]);
    assert_eq!(report.conversations, 1);
    assert_eq!(report.messages, 1);
    assert_eq!(report.extra(crate::emit::SKIPPED_STATUS_UPDATES), 2);
    assert_eq!(report.extra(crate::emit::SKIPPED_CHANNEL_POSTS), 1);
}

/// The guid of the message in `document` whose text is `text`.
fn guid_of<'a>(document: &'a ir::ConversationDocument, text: &str) -> &'a str {
    &message_of(document, text).guid
}

/// The message in `document` whose text is `text`.
fn message_of<'a>(document: &'a ir::ConversationDocument, text: &str) -> &'a ir::Message {
    document
        .messages
        .iter()
        .find(|m| m.text == text)
        .unwrap_or_else(|| panic!("no message {text:?}"))
}

/// A quoted reply links to the message it quotes in the same chat, found by
/// `reply` equal to that message's `key_id`. Two messages can share the
/// first 17 characters of their ids, so the whole id decides which one is
/// quoted. A reply whose quoted message is not in the chat, or whose `reply`
/// is only the start of an id, is still a reply, with no link, and an id
/// that names a message in another chat links nothing.
#[test]
fn a_reply_links_to_the_message_it_quotes_in_the_same_chat() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/replies.json");
    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&fixture).expect("read fixture"))
            .expect("parse fixture");

    let (_, documents) = convert_to_documents(&json);
    let sam = &documents["+15555550122"];
    let saturday = guid_of(sam, "Or Saturday");

    assert_eq!(message_of(sam, "Lunch on Friday?").reply_to, None);
    assert_eq!(message_of(sam, "Or Saturday").reply_to, None);
    assert_eq!(
        message_of(sam, "Saturday works").reply_to,
        Some(ir::ReplyTo {
            guid: Some(saturday.to_string()),
            part_index: None,
        }),
        "the whole id picks the second of two messages whose ids start the same"
    );
    let fields: Vec<&str> = message_of(sam, "Saturday works")
        .source
        .as_ref()
        .expect("source")
        .fields
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        fields,
        vec!["jid", "key_id"],
        "reply_to records the reply, so source.fields carries no copy of it"
    );
    let no_link = Some(ir::ReplyTo {
        guid: None,
        part_index: None,
    });
    assert_eq!(
        message_of(sam, "About that photo from last year").reply_to,
        no_link,
        "the quoted message is not in the export"
    );
    assert_eq!(
        message_of(sam, "Quotes the start of an id").reply_to,
        no_link,
        "the start of an id is not the id"
    );

    let ada = &documents["+15555550133"];
    assert_eq!(
        message_of(ada, "Did Sam say Saturday?").reply_to,
        no_link,
        "a key from another chat links nothing"
    );
}

/// A file from a release of the fork older than the one pinned has
/// `full_key_id`, and its `key_id` is the first 17 characters of the id on
/// an iPhone, which two messages can share. It is refused, with a message
/// that names the release to export with.
#[test]
fn a_json_from_an_older_release_of_the_fork_is_refused() {
    let mut old_row = row("3EB0A1B2C3D4E5F6A", 1_609_459_200.into(), "Hello".into());
    old_row.as_object_mut().unwrap().insert(
        "full_key_id".into(),
        "3EB0A1B2C3D4E5F6A7B8C9D0E1F2A3B4".into(),
    );
    let json = serde_json::json!({
        "15555550122@s.whatsapp.net": {
            "name": "Sam", "members": null, "messages": { "K1": old_row }
        }
    });
    let dir = tempfile::tempdir().expect("tempdir");
    let json_path = dir.path().join("result.json");
    fs::write(&json_path, json.to_string()).expect("write json");
    let err = convert_export(ConvertExportArgs {
        json_path: &json_path,
        output: &dir.path().join("out"),
        media_search_roots: &[],
        owner_identity: None,
        backup_taken_at_unix_ms: None,
        convert_run: ConvertRun::default(),
    })
    .expect_err("refused");
    let text = format!("{err:#}");
    assert!(text.contains("full_key_id"), "{text}");
    assert!(text.contains(crate::WTSEXPORTER_RELEASE), "{text}");
}

/// wtsexporter writes "Unsupported WhatsApp internal message." for a row it
/// has no text for, such as an iPhone group event stored as a bare number.
/// Nobody sent it, so it is not written, and it is counted in the run
/// summary. The same words typed by a person are a message.
#[test]
fn a_row_wtsexporter_has_no_text_for_is_skipped_and_counted() {
    let text = "Unsupported WhatsApp internal message.";
    let mut internal = row("K2", 1_609_459_201.into(), text.into());
    internal
        .as_object_mut()
        .unwrap()
        .insert("meta".into(), true.into());
    let json = serde_json::json!({
        "15555550122@s.whatsapp.net": {
            "name": "Sam Example",
            "members": null, "messages": {
                "K1": row("K1", 1_609_459_200.into(), "Hello".into()),
                "K2": internal,
                "K3": row("K3", 1_609_459_202.into(), text.into()),
            }
        }
    });

    let (report, documents) = convert_to_documents(&json);
    let texts: Vec<&str> = documents["+15555550122"]
        .messages
        .iter()
        .map(|m| m.text.as_str())
        .collect();
    assert_eq!(texts, vec!["Hello", text]);
    assert_eq!(report.extra(crate::emit::SKIPPED_INTERNAL_MESSAGES), 1);
}

/// Each reaction the fork writes in `reaction_details` is on the message
/// as a `Reaction`, under the reactor's WhatsApp id: the phone number when
/// `jid` is a phone id, else the `@lid` id. The owner's own reactions carry
/// `is_from_me` and no id. A message with `[]`, with `null`, or from an
/// older export without the field has none, and the raw `reactions` map is
/// no longer copied into `source.fields`.
#[test]
fn reactions_are_on_the_message_under_the_reactors_id() {
    use ir::Reaction;
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/reactions.json");
    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&fixture).expect("read fixture"))
            .expect("parse fixture");
    let reaction = |emoji: &str, is_from_me: bool, reactor: Option<&str>| Reaction {
        part_index: 0,
        kind: "emoji".into(),
        emoji: Some(emoji.into()),
        is_from_me,
        reactor_identity: reactor.map(str::to_string),
        reactor_display_name: None,
    };

    let (_, documents) = convert_to_documents(&json);
    let sam = &documents["+15555550122"];
    assert_eq!(
        message_of(sam, "Lunch on Friday?").reactions,
        vec![
            reaction("👍", false, Some("+15555550122")),
            reaction("❤️", true, None),
        ],
        "Android shape: a reaction by the peer and one by the owner"
    );
    for text in [
        "No reactions here",
        "From an older export",
        "Reactions not known",
    ] {
        assert_eq!(message_of(sam, text).reactions, vec![], "{text}");
    }
    for message in &sam.messages {
        let fields: Vec<&str> = message
            .source
            .as_ref()
            .expect("source")
            .fields
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            fields,
            vec!["jid", "key_id"],
            "{}: reactions are on the message, so source.fields carries no copy",
            message.text
        );
    }

    let group = documents
        .values()
        .find(|document| document.conversation.group_title.as_deref() == Some("Family Chat"))
        .expect("the group");
    assert_eq!(
        message_of(group, "Who likes this?").reactions,
        vec![
            reaction("👍", false, Some("+15555550144")),
            reaction("🔥", false, Some("+15555550155")),
            reaction("🎉", false, Some("222333444555666@lid")),
            reaction("😮", false, None),
            reaction("❤️", true, None),
        ],
        "iPhone shape: a phone id, a phone id resolved from an @lid id, an unmapped @lid id, no id, and the owner"
    );
}

/// A group event the fork gives a `group_action` text is an announcement
/// with that text, sent by the member who acted, and keeps the id the text
/// names in `source.fields`. One whose `group_action` is `null`, of a kind
/// the backup does not state, is written as before: a message with its
/// `data` as its text.
#[test]
fn a_group_event_with_a_text_is_an_announcement() {
    use ir::{Direction, MessageKind};
    let fixture =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/group-events.json");
    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&fixture).expect("read fixture"))
            .expect("parse fixture");

    let (_, documents) = convert_with_owner(&json, Some("+15555550100"));
    let group = documents
        .values()
        .find(|document| document.conversation.group_title.as_deref() == Some("Book club"))
        .expect("the group");
    let named_id = |message: &ir::Message| {
        message
            .source
            .as_ref()
            .and_then(|source| source.fields.get("group_action_jid"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    };

    for (text, sender, named) in [
        (
            "Ada Example joined the group",
            "+15555550133",
            "15555550133@s.whatsapp.net",
        ),
        (
            "Cy Example changed the group name to Book club.",
            "+15555550155",
            "15555550155@s.whatsapp.net",
        ),
        (
            "Ben Example left the group",
            "+15555550144",
            "15555550144@s.whatsapp.net",
        ),
    ] {
        let message = message_of(group, text);
        assert_eq!(message.message_kind, MessageKind::Announcement, "{text}");
        assert_eq!(message.direction, Direction::Incoming, "{text}");
        assert_eq!(message.sender.identity.as_deref(), Some(sender), "{text}");
        assert_eq!(named_id(message).as_deref(), Some(named), "{text}");
    }

    let by_owner = message_of(group, "You changed the group name to Reading club.");
    assert_eq!(by_owner.message_kind, MessageKind::Announcement);
    assert_eq!(by_owner.direction, Direction::Outgoing);
    assert_eq!(
        named_id(by_owner),
        None,
        "the fork names no id for the owner"
    );

    for text in ["Welcome, Ada", "An event the backup does not state"] {
        let message = message_of(group, text);
        assert_eq!(message.message_kind, MessageKind::Sms, "{text}");
        assert_eq!(named_id(message), None, "{text}");
    }
    assert_eq!(group.messages.len(), 6);
}
