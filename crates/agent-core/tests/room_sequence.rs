//! Room cursors follow numeric order and never wrap at exhaustion.
use agent_core::state::{InvalidRoomId, RoomId};

#[test]
fn room_cursors_follow_numeric_order_and_allocate_checked_successors() {
    let nine: RoomId = "M-9".parse().unwrap();
    let ten: RoomId = "M-10".parse().unwrap();
    assert!(nine < ten);
    assert_eq!(RoomId::next(None).unwrap().to_string(), "M-1");
    assert_eq!(RoomId::next(Some(&nine)), Ok(ten));
    let maximum: RoomId = "M-18446744073709551615".parse().unwrap();
    assert_eq!(RoomId::next(Some(&maximum)), Err(InvalidRoomId));
}
