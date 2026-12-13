//! Decision example mirroring `packages/ai/examples/media/decisions.ts`.
//!
//! Run live with:
//! `OPENAI_API_KEY=... cargo run --example media_decisions`

#[cfg(not(all(feature = "reqwest-transport", feature = "decision")))]
fn main() {}

#[cfg(all(feature = "reqwest-transport", feature = "decision"))]
mod app {
    use std::path::Path;

    use opencode_ai::{
        ChoiceOption, Client, DecisionAnswer, DecisionPart, DecisionQuestion, DecisionRequest,
        MediaAsset, Result, ScoreLevel,
    };
    // #region decisions
    use opencode_ai::providers::openai;
    // #endregion

    pub async fn run(
        client: &Client,
        provider: openai::OpenAi,
        photo_path: &Path,
    ) -> Result<Vec<DecisionAnswer>> {
        // #region decisions
        let photo = MediaAsset::from_file(photo_path).await?;
        let response = client
            .decide(DecisionRequest::new(
                provider.decision("gpt-6-luna"),
                [
                    DecisionPart::text(
                        "I was charged twice for this order. Please refund the duplicate payment.",
                    ),
                    DecisionPart::media(photo),
                ],
                [
                    DecisionQuestion::predicate("refund", "Is the customer asking for a refund?"),
                    DecisionQuestion::choice(
                        "department",
                        "Which team should handle this?",
                        [
                            ChoiceOption::with_description("billing", "Payments and refunds"),
                            ChoiceOption::new("technical"),
                        ],
                    ),
                    DecisionQuestion::score(
                        "urgency",
                        "How urgent is this?",
                        [
                            ScoreLevel::new("Can wait"),
                            ScoreLevel::new("Needs prompt attention"),
                            ScoreLevel::new("Blocking revenue"),
                        ],
                    ),
                ],
            ))
            .await?;
        // #endregion
        Ok(response.answers)
    }

    pub fn default_provider() -> openai::OpenAi {
        openai::OpenAi::from_env()
    }
}

#[cfg(all(feature = "reqwest-transport", feature = "decision"))]
#[tokio::main]
async fn main() -> opencode_ai::Result<()> {
    let client = opencode_ai::Client::default_http();
    let photo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../ai/examples/assets/photo.jpg");
    let answers = app::run(&client, app::default_provider(), &photo).await?;
    println!("{answers:?}");
    Ok(())
}

#[cfg(all(test, feature = "reqwest-transport", feature = "decision"))]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use opencode_ai::{ChoiceValue, Client, DecisionAnswer};
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    use super::app;

    #[tokio::test]
    async fn replays_example_media_decisions() {
        let transport =
            CassetteTransport::load("examples/media/decisions", ReplayOptions::default())
                .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let photo =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../ai/examples/assets/photo.jpg");

        let answers = app::run(&client, app::default_provider().api_key("fixture"), &photo)
            .await
            .unwrap();
        assert_eq!(answers.len(), 3);
        match &answers[0] {
            DecisionAnswer::Predicate { name, probability } => {
                assert_eq!(name, "refund");
                assert!(*probability > 0.5);
            }
            other => panic!("expected predicate answer, got {other:?}"),
        }
        match &answers[1] {
            DecisionAnswer::Choice { name, choice, .. } => {
                assert_eq!(name, "department");
                assert_eq!(choice, &ChoiceValue::from("billing"));
            }
            other => panic!("expected choice answer, got {other:?}"),
        }
        match &answers[2] {
            DecisionAnswer::Score { name, score, .. } => {
                assert_eq!(name, "urgency");
                assert!((0.0..=2.0).contains(score));
            }
            other => panic!("expected score answer, got {other:?}"),
        }
        transport.assert_exhausted();
    }
}
