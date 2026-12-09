pub fn check_address(data: &[u8]) {
    crate::net::address_fuzz::check_address(data);
}

pub fn read_http_response(data: &[u8]) {
    crate::net::http_fuzz::read_response(data);
}

pub fn play_job(data: &[u8]) {
    crate::net::job_fuzz::play_job(data);
}

pub fn play_sqes(data: &[u8]) {
    crate::layout::sqe_fuzz::play_sqes(data);
}

pub fn play_nak(data: &[u8]) {
    crate::sandbox::fuzz::play_nak(data);
}

#[cfg(target_arch = "x86_64")]
pub fn compare_engines(data: &[u8]) {
    crate::sandbox::fuzz::compare_engines(data);
}

pub fn play_mmu(data: &[u8]) {
    crate::sandbox::fuzz::play_mmu(data);
}

pub fn play_pass0(data: &[u8]) {
    let _ = crate::layout::fuzz::play_pass0(data);
}

pub fn decode_image(data: &[u8]) {
    crate::encoded_images::fuzz::decode_image(data);
}
