pub fn check_address(data: &[u8]) {
    crate::net::address_fuzz::check_address(data);
}

pub fn play_job(data: &[u8]) {
    crate::net::job_fuzz::play_job(data);
}

pub fn play_sqes(data: &[u8]) {
    crate::layout::sqe_fuzz::play_sqes(data);
}
