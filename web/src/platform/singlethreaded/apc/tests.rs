#![allow(clippy::expect_used, clippy::panic)]

use std::{any::TypeId, error::Error};

use js_sys::{ArrayBuffer, Uint8Array};
use maplibre::io::{
    apc::{Context, IntoMessage, SendError},
    tile_retry::{RequestKind, TileRequestOutcome},
};
use wasm_bindgen_test::*;

use super::*;
use crate::platform::singlethreaded::transferables::FlatBufferTransferable;

#[wasm_bindgen_test]
fn every_wire_tag_preserves_payload_bytes() {
    let bytes = [1, 4, 7, 9];
    for tag in [
        WebMessageTag::TileTessellated,
        WebMessageTag::LayerMissing,
        WebMessageTag::LayerTessellated,
        WebMessageTag::LayerIndexed,
        WebMessageTag::LayerRaster,
        WebMessageTag::LayerRasterMissing,
        WebMessageTag::SymbolLayerTessellated,
        WebMessageTag::LayerDem,
        WebMessageTag::LayerDemMissing,
    ] {
        let source = Uint8Array::from(bytes.as_slice()).buffer();
        let payload = FlatBufferTransferable::from_array_buffer(tag, source);
        let (actual_tag, buffer) =
            prepare_message(IntoMessage::into(payload)).expect("supported tag");
        assert_eq!(actual_tag, tag);
        assert_eq!(Uint8Array::new(&buffer).to_vec(), bytes);
    }
}

#[wasm_bindgen_test]
fn foreign_tags_and_wrong_payloads_are_typed_errors() {
    let foreign = prepare_message(Message::new(&8_u32, Box::new(1_u32))).expect_err("foreign tag");
    assert!(matches!(foreign, SendError::UnsupportedTag { .. }));
    let error = prepare_message(Message::new(&WebMessageTag::LayerDem, Box::new(1_u32)))
        .expect_err("wrong payload");
    let source = error
        .source()
        .expect("payload cause")
        .downcast_ref::<maplibre::io::apc::MessageError>()
        .expect("typed payload cause");
    assert_eq!(source.actual, TypeId::of::<u32>());
}

#[wasm_bindgen_test]
fn dem_reply_outside_a_worker_returns_a_transport_error() {
    let context = wire::PassingContext::new();
    let payload = FlatBufferTransferable::from_array_buffer(
        WebMessageTag::LayerDemMissing,
        ArrayBuffer::new(0),
    );
    let error = context.send_back(payload).expect_err("no worker global");
    assert!(matches!(error, SendError::Transmission { .. }));
    assert!(matches!(
        error
            .source()
            .expect("transport cause")
            .downcast_ref::<WebError>(),
        Some(WebError::TypeError(_))
    ));
}

#[wasm_bindgen_test]
fn final_outcomes_round_trip_with_attempt_and_retry_state() {
    use maplibre::io::tile_retry::RequestDisposition;
    for kind in [RequestKind::Raster, RequestKind::Dem, RequestKind::Vector] {
        for disposition in [RequestDisposition::Complete, RequestDisposition::Retry] {
            let expected = TileRequestOutcome {
                coords: Default::default(),
                kind,
                attempt: Some(73),
                disposition,
            };
            let message = IntoMessage::into(expected);
            let message = message.with_attempt(73);
            let (tag, buffer) = prepare_message(message).expect("outcome encoded");
            let wire_tag = WebMessageTag::from_u32(tag as u32).expect("wire tag");
            let message = decode_message(wire_tag, buffer).expect("outcome decoded");
            assert!(message.has_tag(kind.message_tag()));
            assert_eq!(message.attempt(), Some(73));
            let actual = message
                .into_transferable::<TileRequestOutcome>()
                .expect("outcome payload");
            assert_eq!(actual.coords, expected.coords);
            assert_eq!(actual.kind, expected.kind);
            assert_eq!(actual.attempt, expected.attempt);
            assert_eq!(actual.disposition, expected.disposition);
        }
    }
}

#[wasm_bindgen_test]
fn malformed_outcome_payloads_retain_typed_errors() {
    let error = prepare_message(Message::new(
        RequestKind::Raster.message_tag(),
        Box::new(17_u32),
    ))
    .expect_err("wrong native payload");
    assert!(matches!(error, SendError::Payload(_)));
    let error = decode_message(
        WebMessageTag::TileRequestOutcome,
        Uint8Array::from(&[255_u8][..]).buffer(),
    )
    .expect_err("invalid encoded outcome");
    let CallError::Deserialize(cause) = error else {
        panic!("decode error");
    };
    assert!(cause.is::<TrackedPayloadError>());
}

#[wasm_bindgen_test]
fn tracked_vector_payloads_round_trip_without_losing_tags_or_attempt_bits() {
    for tag in [
        WebMessageTag::TileTessellated,
        WebMessageTag::LayerMissing,
        WebMessageTag::LayerTessellated,
        WebMessageTag::SymbolLayerTessellated,
        WebMessageTag::LayerIndexed,
    ] {
        let expected = [1_u8, 3, 5, 9];
        let data = FlatBufferTransferable::from_array_buffer(
            tag,
            Uint8Array::from(expected.as_slice()).buffer(),
        );
        let (wire, buffer) =
            prepare_message(IntoMessage::into(data).with_attempt(u64::MAX - 7)).expect("encoded");
        assert_eq!(wire, WebMessageTag::TrackedPayload);
        let message = decode_message(wire, buffer).expect("decoded");
        assert!(message.has_tag(tag.to_static()));
        assert_eq!(message.attempt(), Some(u64::MAX - 7));
        assert_eq!(
            message
                .into_transferable::<FlatBufferTransferable>()
                .expect("payload")
                .data(),
            expected
        );
    }
}

#[wasm_bindgen_test]
fn malformed_tracking_headers_are_typed_errors() {
    let error = decode_message(WebMessageTag::TrackedPayload, ArrayBuffer::new(11))
        .expect_err("short header");
    let CallError::Deserialize(cause) = error else {
        panic!("decode error");
    };
    assert!(cause.is::<TrackedPayloadError>());
    let mut bytes = [0_u8; 12];
    bytes[..4].copy_from_slice(&(WebMessageTag::TrackedPayload as u32).to_le_bytes());
    let error = decode_message(
        WebMessageTag::TrackedPayload,
        Uint8Array::from(bytes.as_slice()).buffer(),
    )
    .expect_err("nested envelope");
    let CallError::Deserialize(cause) = error else {
        panic!("decode error");
    };
    assert!(cause.is::<TrackedPayloadError>());
}

mod image_payloads;

#[wasm_bindgen_test]
fn a_provided_images_report_round_trips_with_its_attempt_and_sources() {
    use maplibre::sdf::provided::{ProvidedImagesReport, ProvidedImagesState};
    for state in [
        ProvidedImagesState::Awaiting,
        ProvidedImagesState::Settled,
        ProvidedImagesState::Retry,
    ] {
        let expected = ProvidedImagesReport {
            coords: Default::default(),
            attempt: Some(9),
            names: vec!["shield:US:I\n287".to_owned(), "shield:\n609".to_owned()],
            sources: vec![
                ("roads".to_owned(), vec!["shield:US:I\n287".to_owned()]),
                ("places".to_owned(), Vec::new()),
            ],
            partial: state == ProvidedImagesState::Settled,
            pixel_ratio: 2.0,
            state,
        };
        let message = IntoMessage::into(expected.clone()).with_attempt(9);
        let (tag, buffer) = prepare_message(message).expect("report encoded");
        let wire_tag = WebMessageTag::from_u32(tag as u32).expect("wire tag");
        let message = decode_message(wire_tag, buffer).expect("report decoded");
        assert!(message.has_tag(ProvidedImagesReport::message_tag()));
        assert_eq!(message.attempt(), Some(9));
        let actual = message
            .into_transferable::<ProvidedImagesReport>()
            .expect("report payload");
        assert_eq!(*actual, expected);
    }
}

#[wasm_bindgen_test]
fn passing_apc_reports_arrivals_until_receive_offers_them() {
    use crate::platform::UsedOffscreenKernelEnvironment;

    let received = Rc::new(RefCell::new(Received::default()));
    let apc = PassingAsyncProcedureCall {
        workers: Vec::new(),
        listeners: Vec::new(),
        buffer: RefCell::new(Vec::new()),
        scratch: RefCell::default(),
        outgoing: RefCell::default(),
        batch_open: Cell::new(true),
        boot_unthrottled: Cell::new(true),
        received: received.clone(),
        assignments: RefCell::default(),
        styles: RefCell::default(),
    };
    assert!(!<PassingAsyncProcedureCall as AsyncProcedureCall<
        UsedOffscreenKernelEnvironment,
    >>::has_arrivals(&apc));
    received.borrow_mut().messages.push(Message::new(
        &WebMessageTag::LayerDemMissing,
        Box::new(1_u32),
    ));
    assert!(<PassingAsyncProcedureCall as AsyncProcedureCall<
        UsedOffscreenKernelEnvironment,
    >>::has_arrivals(&apc));
    assert!(
        <PassingAsyncProcedureCall as AsyncProcedureCall<
            UsedOffscreenKernelEnvironment,
        >>::has_arrivals(&apc),
        "peeking arrivals does not consume them"
    );
    let matched: Vec<_> = <PassingAsyncProcedureCall as AsyncProcedureCall<
        UsedOffscreenKernelEnvironment,
    >>::receive(&apc, |_| false)
    .collect();
    assert!(matched.is_empty());
    assert!(
        <PassingAsyncProcedureCall as AsyncProcedureCall<
            UsedOffscreenKernelEnvironment,
        >>::has_arrivals(&apc),
        "buffered unmatched messages stay visible to has_arrivals until their consumer drains them"
    );
    let drained: Vec<_> = <PassingAsyncProcedureCall as AsyncProcedureCall<
        UsedOffscreenKernelEnvironment,
    >>::receive(&apc, |_| true)
    .collect();
    assert_eq!(drained.len(), 1);
    assert!(!<PassingAsyncProcedureCall as AsyncProcedureCall<
        UsedOffscreenKernelEnvironment,
    >>::has_arrivals(&apc));
}
