# Windows atomic rename under reader contention

TypeScript retries a busy atomic replacement 20 times at 10 ms intervals. The native client retries the
rename up to 500 times at 2 ms intervals. Multiple readers that deny delete sharing can leave only short
gaps between opens. The tighter polling interval gives the atomic rename more chances to use those gaps.
The nominal retry delay grows from 200 ms to 1 s. A storage update holds its lock during these retries.
A file that stays busy still returns an error. Both clients keep the original file until the replacement succeeds.
