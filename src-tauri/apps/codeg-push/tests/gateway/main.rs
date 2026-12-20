//! The gateway end to end in-process, against fake APNs, FCM and OAuth
//! servers (design §8, item 1).

mod common;
mod register;
mod send_apns;
mod send_checks;
mod send_fcm;
mod status;
