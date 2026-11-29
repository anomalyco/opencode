use serde::Serialize;

#[derive(Serialize)]
pub struct PatchCounts {
    pub additions: usize,
    pub deletions: usize,
}

/// Counts `+` and `-` changed lines in a unified diff without allocating `patch.split("\n")` arrays in JS.
pub fn count_patch(patch: &str) -> PatchCounts {
    let mut additions = 0usize;
    let mut deletions = 0usize;
    for line in patch.as_bytes().split(|&b| b == b'\n') {
        if line.starts_with(b"+") && !line.starts_with(b"+++") {
            additions += 1;
        } else if line.starts_with(b"-") && !line.starts_with(b"---") {
            deletions += 1;
        }
    }
    PatchCounts { additions, deletions }
}

/// LCS line alignment matching `EditTool`'s `alignLines(before, after)` without allocating huge JS typed arrays.
pub fn align_lines(before: &[String], after: &[String]) -> Vec<Option<usize>> {
    let n = before.len();
    let m = after.len();
    let width = m + 1;
    let mut table = vec![0u32; (n + 1) * width];

    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[i * width + j] = if before[i] == after[j] {
                table[(i + 1) * width + j + 1] + 1
            } else {
                table[(i + 1) * width + j].max(table[i * width + j + 1])
            };
        }
    }

    let mut result = vec![None; m];
    let mut gap_before: Vec<usize> = Vec::new();
    let mut gap_after: Vec<usize> = Vec::new();
    let flush = |result: &mut [Option<usize>], gb: &mut Vec<usize>, ga: &mut Vec<usize>| {
        for (k, &j) in ga.iter().enumerate() {
            result[j] = gb.get(k).copied();
        }
        gb.clear();
        ga.clear();
    };

    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if before[i] == after[j] {
            flush(&mut result, &mut gap_before, &mut gap_after);
            result[j] = Some(i);
            i += 1;
            j += 1;
            continue;
        }
        if table[(i + 1) * width + j] >= table[i * width + j + 1] {
            gap_before.push(i);
            i += 1;
        } else {
            gap_after.push(j);
            j += 1;
        }
    }
    while i < n {
        gap_before.push(i);
        i += 1;
    }
    while j < m {
        gap_after.push(j);
        j += 1;
    }
    flush(&mut result, &mut gap_before, &mut gap_after);
    result
}
