use sgfx_backend_scarlet_agx::{
    DeviceInfoView, DeviceState, NativeResult, ValidationError as E, validate_device_info,
    validate_response,
};

const ID: &[u8] = b"test-kernel-identity";
const MEMORY: u32 = 1 << 1;
const QUEUE: u32 = 1 << 2;
const LIMIT: u32 = 2 * 1024 * 1024;

struct Fixture {
    id: [u8; 32],
    opaque: [u8; 64],
}
impl Fixture {
    fn new() -> Self {
        let mut id = [0xa5; 32];
        id[..ID.len()].copy_from_slice(ID);
        Self {
            id,
            opaque: [0xff; 64],
        }
    }

    fn info(&self) -> DeviceInfoView<'_> {
        DeviceInfoView {
            abi_version: 1,
            result: 0,
            device_state: 1,
            execution_support: MEMORY,
            max_opaque_command_size: 0,
            reserved: 0,
            backend_id_len: ID.len() as u32,
            backend_info_len: 64,
            backend_id: &self.id,
            backend_info: &self.opaque,
        }
    }
}

#[test]
fn ready_memory_only_device_needs_no_queue_or_dialect() {
    let fixture = Fixture::new();
    let admission = validate_device_info(fixture.info(), ID).unwrap();
    assert_eq!(admission.state(), DeviceState::Ready);
    assert_eq!(admission.reported_execution_support(), MEMORY);
    assert_eq!(admission.reported_command_limit(), 0);
    assert_eq!(admission.require_ready(), Ok(()));
    assert_eq!(admission.require_memory(), Ok(()));
}

#[test]
fn kernel_info_and_identifier_padding_are_opaque() {
    let fixture = Fixture::new();
    // Neither array is NUL terminated. Only the declared ID bytes participate.
    assert!(validate_device_info(fixture.info(), ID).is_ok());
    let mut info = fixture.info();
    info.backend_info_len = 0;
    assert!(validate_device_info(info, ID).is_ok());
}

#[test]
fn full_length_identifier_is_supported_without_a_terminator() {
    let fixture = Fixture::new();
    let mut info = fixture.info();
    info.backend_id_len = 32;
    assert!(validate_device_info(info, &fixture.id).is_ok());
}

#[test]
fn malformed_identifier_lengths_are_rejected_before_slicing() {
    let fixture = Fixture::new();
    for len in [0, 33, u32::MAX] {
        let mut info = fixture.info();
        info.backend_id_len = len;
        assert_eq!(
            validate_device_info(info, ID),
            Err(E::InvalidBackendIdLength(len))
        );
    }
    // Regression: clamping an overlong response to 32 could otherwise match.
    let mut info = fixture.info();
    info.backend_id_len = 33;
    assert_eq!(
        validate_device_info(info, &fixture.id),
        Err(E::InvalidBackendIdLength(33))
    );
}

#[test]
fn malformed_opaque_lengths_are_rejected_without_parsing_the_bytes() {
    let fixture = Fixture::new();
    for len in [65, u32::MAX] {
        let mut info = fixture.info();
        info.backend_info_len = len;
        assert_eq!(
            validate_device_info(info, ID),
            Err(E::InvalidBackendInfoLength(len))
        );
    }
}

#[test]
fn identity_matching_is_exact_including_length() {
    let fixture = Fixture::new();
    for expected in [b"other".as_slice(), &ID[..ID.len() - 1], &fixture.id] {
        assert_eq!(
            validate_device_info(fixture.info(), expected),
            Err(E::WrongBackend)
        );
    }
    let mut info = fixture.info();
    info.backend_id_len += 1;
    assert_eq!(validate_device_info(info, ID), Err(E::WrongBackend));
}

#[test]
fn missing_or_oversized_expected_identity_is_not_a_wildcard() {
    let fixture = Fixture::new();
    assert_eq!(
        validate_device_info(fixture.info(), &[]),
        Err(E::InvalidExpectedIdentity)
    );
    assert_eq!(
        validate_device_info(fixture.info(), &[b'x'; 33]),
        Err(E::InvalidExpectedIdentity)
    );
}

#[test]
fn all_nonmatching_abi_versions_fail_even_on_success() {
    let fixture = Fixture::new();
    for version in [0, 2, u32::MAX] {
        let mut info = fixture.info();
        info.abi_version = version;
        assert_eq!(validate_device_info(info, ID), Err(E::AbiMismatch(version)));
        assert_eq!(validate_response(version, 0), Err(E::AbiMismatch(version)));
    }
}

#[test]
fn every_explicit_native_failure_is_preserved() {
    let fixture = Fixture::new();
    for (code, expected) in [
        (1, NativeResult::InvalidAbi),
        (2, NativeResult::InvalidArgument),
        (3, NativeResult::OutOfResources),
        (4, NativeResult::InvalidState),
        (5, NativeResult::Unsupported),
        (6, NativeResult::Busy),
        (7, NativeResult::DeviceLost),
    ] {
        let mut info = fixture.info();
        info.result = code;
        assert_eq!(
            validate_device_info(info, ID),
            Err(E::NativeResult(expected))
        );
        assert_eq!(validate_response(1, code), Err(E::NativeResult(expected)));
    }
    assert_eq!(validate_response(1, 0), Ok(()));
}

#[test]
fn unknown_result_codes_never_become_success() {
    let fixture = Fixture::new();
    for code in [8, 255, u32::MAX] {
        let mut info = fixture.info();
        info.result = code;
        assert_eq!(validate_device_info(info, ID), Err(E::UnknownResult(code)));
    }
}

#[test]
fn reserved_fields_are_checked() {
    let fixture = Fixture::new();
    let mut info = fixture.info();
    info.reserved = 1;
    assert_eq!(validate_device_info(info, ID), Err(E::Reserved));
}

#[test]
fn unavailable_and_lost_devices_never_admit_memory_even_with_support_bits() {
    let fixture = Fixture::new();
    for (state, parsed, error) in [
        (0, DeviceState::Unavailable, E::Unavailable),
        (2, DeviceState::Lost, E::DeviceLost),
    ] {
        let mut info = fixture.info();
        info.device_state = state;
        let admission = validate_device_info(info, ID).unwrap();
        assert_eq!(admission.state(), parsed);
        assert_eq!(admission.require_ready(), Err(error));
        assert_eq!(admission.require_memory(), Err(error));
    }
}

#[test]
fn unknown_states_are_malformed_not_unavailable_or_ready() {
    let fixture = Fixture::new();
    for state in [3, 255, u32::MAX] {
        let mut info = fixture.info();
        info.device_state = state;
        assert_eq!(
            validate_device_info(info, ID),
            Err(E::UnknownDeviceState(state))
        );
    }
}

#[test]
fn readiness_does_not_imply_memory_support() {
    let fixture = Fixture::new();
    let mut info = fixture.info();
    info.execution_support = 0;
    let admission = validate_device_info(info, ID).unwrap();
    assert_eq!(admission.require_ready(), Ok(()));
    assert_eq!(admission.require_memory(), Err(E::MemoryUnsupported));
}

#[test]
fn unrecognized_execution_bits_fail_closed_at_the_pinned_abi() {
    let fixture = Fixture::new();
    for unknown in [1 << 12, 1 << 31] {
        let mut info = fixture.info();
        info.execution_support |= unknown;
        assert_eq!(
            validate_device_info(info, ID),
            Err(E::UnknownExecutionSupport(unknown))
        );
    }
}

#[test]
fn queue_limits_must_agree_with_the_queue_bit_and_generic_bound() {
    let fixture = Fixture::new();
    let mut info = fixture.info();
    info.execution_support |= QUEUE;
    assert_eq!(
        validate_device_info(info, ID),
        Err(E::InconsistentQueueLimit)
    );
    for limit in [1, LIMIT] {
        info.max_opaque_command_size = limit;
        assert_eq!(
            validate_device_info(info, ID)
                .unwrap()
                .reported_command_limit(),
            limit
        );
    }
    for limit in [LIMIT + 1, u32::MAX] {
        info.max_opaque_command_size = limit;
        assert_eq!(
            validate_device_info(info, ID),
            Err(E::InvalidCommandLimit(limit))
        );
    }
    info.execution_support = MEMORY;
    info.max_opaque_command_size = 1;
    assert_eq!(
        validate_device_info(info, ID),
        Err(E::InconsistentQueueLimit)
    );
}
