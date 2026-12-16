//! Group consecutive tokens with the same speaker into speaker turns (`SpeakerTurns.group` in TS).

pub fn group_by_speaker<T, K, F>(items: &[T], mut speaker: F) -> Vec<Vec<&T>>
where
    K: PartialEq,
    F: FnMut(&T) -> K,
{
    let mut turns: Vec<(K, Vec<&T>)> = Vec::new();
    for item in items {
        let key = speaker(item);
        if let Some((last_key, last_items)) = turns.last_mut()
            && *last_key == key
        {
            last_items.push(item);
            continue;
        }
        turns.push((key, vec![item]));
    }
    turns.into_iter().map(|(_, group)| group).collect()
}
