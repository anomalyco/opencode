//! Safe slice wrappers for `bp_pair_*` C ABI symbols.

use super::{BloodP2pLib, in_ptr, out_ptr};

impl BloodP2pLib {
    pub(crate) fn pair_code_parse(&self, input: &[u8], out: &mut [u8]) -> i32 {
        self.enter();
        let (ip, il) = in_ptr(input);
        let (op, ol) = out_ptr(out);
        // SAFETY: Input and output buffers are valid and disjoint.
        #[allow(unsafe_code)]
        unsafe { (self.bp_pair_code_parse)(ip, il, op, ol) }
    }

    pub(crate) fn pair_lookup_buckets(
        &self,
        unix_secs: u64,
        bucket_secs: u64,
        out: &mut [u8; 24],
    ) -> i32 {
        self.enter();
        // SAFETY: `out` is a valid 24-byte writable buffer.
        #[allow(unsafe_code)]
        unsafe { (self.bp_pair_lookup_buckets)(unix_secs, bucket_secs, out.as_mut_ptr(), 24) }
    }

    pub(crate) fn pair_derive_lookup_key(
        &self,
        code: &[u8],
        bucket: u64,
        mem_kib: u32,
        iterations: u32,
        parallelism: u32,
        out: &mut [u8; 96],
    ) -> i32 {
        self.enter();
        let (cp, cl) = in_ptr(code);
        // SAFETY: `code` and `out` are valid, disjoint buffers.
        #[allow(unsafe_code)]
        unsafe {
            (self.bp_pair_derive_lookup_key)(
                cp, cl, bucket, mem_kib, iterations, parallelism, out.as_mut_ptr(), 96,
            )
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn pair_joiner_start(
        &self,
        code: &[u8],
        lookup_pub: &[u8; 32],
        joiner_pub: &[u8; 32],
        host_pub: &[u8; 32],
        x_rand64: &[u8; 64],
        nonce_a: &[u8; 32],
        out: &mut [u8; 106],
    ) -> i32 {
        self.enter();
        let (cp, cl) = in_ptr(code);
        // SAFETY: All fixed-size input buffers and the 106-byte output buffer are valid and disjoint.
        #[allow(unsafe_code)]
        unsafe {
            (self.bp_pair_joiner_start)(
                cp, cl, lookup_pub.as_ptr(), 32, joiner_pub.as_ptr(), 32,
                host_pub.as_ptr(), 32, x_rand64.as_ptr(), 64, nonce_a.as_ptr(), 32,
                out.as_mut_ptr(), 106,
            )
        }
    }

    pub(crate) fn pair_joiner_recv_hello(
        &self,
        joiner: u64,
        remote_id: &[u8; 32],
        hello_frame: &[u8],
        out: &mut [u8; 34],
    ) -> i32 {
        self.enter();
        let (hp, hl) = in_ptr(hello_frame);
        // SAFETY: All input and output buffers are valid and disjoint.
        #[allow(unsafe_code)]
        unsafe {
            (self.bp_pair_joiner_recv_hello)(
                joiner, remote_id.as_ptr(), 32, hp, hl, out.as_mut_ptr(), 34,
            )
        }
    }

    pub(crate) fn pair_joiner_recv_confirm(
        &self,
        joiner: u64,
        remote_id: &[u8; 32],
        confirm_frame: &[u8],
    ) -> i32 {
        self.enter();
        let (cp, cl) = in_ptr(confirm_frame);
        // SAFETY: Input buffers are valid for their stated lengths.
        #[allow(unsafe_code)]
        unsafe { (self.bp_pair_joiner_recv_confirm)(joiner, remote_id.as_ptr(), 32, cp, cl) }
    }

    pub(crate) fn pair_joiner_send_enroll(
        &self,
        joiner: u64,
        req_buf: &[u8],
        out: &mut [u8],
    ) -> i32 {
        self.enter();
        let (rp, rl) = in_ptr(req_buf);
        let (op, ol) = out_ptr(out);
        // SAFETY: Input and output buffers are valid and disjoint.
        #[allow(unsafe_code)]
        unsafe { (self.bp_pair_joiner_send_enroll)(joiner, rp, rl, op, ol) }
    }

    pub(crate) fn pair_joiner_recv_enroll_resp(
        &self,
        joiner: u64,
        remote_id: &[u8; 32],
        resp_frame: &[u8],
        out: &mut [u8],
    ) -> i32 {
        self.enter();
        let (rp, rl) = in_ptr(resp_frame);
        let (op, ol) = out_ptr(out);
        // SAFETY: All input and output buffers are valid and disjoint.
        #[allow(unsafe_code)]
        unsafe {
            (self.bp_pair_joiner_recv_enroll_resp)(
                joiner, remote_id.as_ptr(), 32, rp, rl, op, ol,
            )
        }
    }

    pub(crate) fn pair_joiner_free(&self, joiner: u64) -> i32 {
        self.enter();
        // SAFETY: Validated C ABI entrypoint freeing a joiner handle once.
        #[allow(unsafe_code)]
        unsafe { (self.bp_pair_joiner_free)(joiner) }
    }
}