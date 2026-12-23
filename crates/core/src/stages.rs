use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageId {
    JobCreation,
    Research,
    ResearchReview,
    Script,
    ScriptReview,
    VoicePersonaSelection,
    VoiceSample,
    SampleReview,
    Narration,
    NarrationReview,
    AssetDiscovery,
    AssetReview,
    AssetAcquisition,
    MediaPreparation,
    HyperframePrepare,
    Render,
    RenderReview,
    ManualEdit,
    Metadata,
    Thumbnail,
    PublishingReview,
    FinalPublishingApproval,
    Upload,
    PublicationConfirmation,
}

pub const ALL_STAGES: [StageId; 24] = [
    StageId::JobCreation,
    StageId::Research,
    StageId::ResearchReview,
    StageId::Script,
    StageId::ScriptReview,
    StageId::VoicePersonaSelection,
    StageId::VoiceSample,
    StageId::SampleReview,
    StageId::Narration,
    StageId::NarrationReview,
    StageId::AssetDiscovery,
    StageId::AssetReview,
    StageId::AssetAcquisition,
    StageId::MediaPreparation,
    StageId::HyperframePrepare,
    StageId::Render,
    StageId::RenderReview,
    StageId::ManualEdit,
    StageId::Metadata,
    StageId::Thumbnail,
    StageId::PublishingReview,
    StageId::FinalPublishingApproval,
    StageId::Upload,
    StageId::PublicationConfirmation,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageKind {
    Automatic,
    Review,
    Manual,
    Terminal,
}

impl StageId {
    pub fn id(&self) -> &'static str {
        match self {
            StageId::JobCreation => "job_creation",
            StageId::Research => "research",
            StageId::ResearchReview => "research_review",
            StageId::Script => "script",
            StageId::ScriptReview => "script_review",
            StageId::VoicePersonaSelection => "voice_persona_selection",
            StageId::VoiceSample => "voice_sample",
            StageId::SampleReview => "sample_review",
            StageId::Narration => "narration",
            StageId::NarrationReview => "narration_review",
            StageId::AssetDiscovery => "asset_discovery",
            StageId::AssetReview => "asset_review",
            StageId::AssetAcquisition => "asset_acquisition",
            StageId::MediaPreparation => "media_preparation",
            StageId::HyperframePrepare => "hyperframe_prepare",
            StageId::Render => "render",
            StageId::RenderReview => "render_review",
            StageId::ManualEdit => "manual_edit",
            StageId::Metadata => "metadata",
            StageId::Thumbnail => "thumbnail",
            StageId::PublishingReview => "publishing_review",
            StageId::FinalPublishingApproval => "final_publishing_approval",
            StageId::Upload => "upload",
            StageId::PublicationConfirmation => "publication_confirmation",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            StageId::JobCreation => "Job creation",
            StageId::Research => "Research",
            StageId::ResearchReview => "Research review",
            StageId::Script => "Script",
            StageId::ScriptReview => "Script review",
            StageId::VoicePersonaSelection => "Voice persona selection",
            StageId::VoiceSample => "Voice sample",
            StageId::SampleReview => "Sample review",
            StageId::Narration => "Narration",
            StageId::NarrationReview => "Narration review",
            StageId::AssetDiscovery => "Asset discovery",
            StageId::AssetReview => "Asset review",
            StageId::AssetAcquisition => "Asset acquisition",
            StageId::MediaPreparation => "Media preparation",
            StageId::HyperframePrepare => "Hyperframe prepare",
            StageId::Render => "Render",
            StageId::RenderReview => "Render review",
            StageId::ManualEdit => "Manual edit",
            StageId::Metadata => "Metadata",
            StageId::Thumbnail => "Thumbnail",
            StageId::PublishingReview => "Publishing review",
            StageId::FinalPublishingApproval => "Final publishing approval",
            StageId::Upload => "Upload",
            StageId::PublicationConfirmation => "Publication confirmation",
        }
    }

    pub fn kind(&self) -> StageKind {
        use StageId::*;
        match self {
            ResearchReview | ScriptReview | SampleReview | NarrationReview | AssetReview
            | RenderReview | PublishingReview => StageKind::Review,
            FinalPublishingApproval => StageKind::Manual,
            ManualEdit => StageKind::Manual,
            PublicationConfirmation => StageKind::Terminal,
            _ => StageKind::Automatic,
        }
    }

    pub fn is_review(&self) -> bool {
        self.kind() == StageKind::Review
    }

    pub fn ordinal(&self) -> i64 {
        ALL_STAGES.iter().position(|s| s == self).unwrap_or(0) as i64
    }

    pub fn parse(value: &str) -> Option<StageId> {
        ALL_STAGES.iter().copied().find(|s| s.id() == value)
    }

    /// Stage that must be regenerated when changes are requested at a review stage.
    pub fn revision_target(&self) -> Option<StageId> {
        use StageId::*;
        match self {
            ResearchReview => Some(Research),
            ScriptReview => Some(Script),
            SampleReview => Some(VoiceSample),
            NarrationReview => Some(Narration),
            AssetReview => Some(AssetDiscovery),
            RenderReview => Some(Render),
            PublishingReview => Some(Metadata),
            FinalPublishingApproval => Some(PublishingReview),
            _ => None,
        }
    }

    /// Upstream stages whose latest artifacts are hashed to form the stage input hash.
    pub fn deps(&self) -> &'static [StageId] {
        use StageId::*;
        match self {
            JobCreation => &[],
            Research => &[JobCreation],
            ResearchReview => &[Research],
            Script => &[Research],
            ScriptReview => &[Script],
            VoicePersonaSelection => &[Script],
            VoiceSample => &[VoicePersonaSelection],
            SampleReview => &[VoiceSample],
            Narration => &[Script, VoicePersonaSelection, VoiceSample],
            NarrationReview => &[Narration],
            AssetDiscovery => &[Script],
            AssetReview => &[AssetDiscovery],
            AssetAcquisition => &[AssetDiscovery],
            MediaPreparation => &[Narration, AssetAcquisition],
            HyperframePrepare => &[Script, MediaPreparation, AssetAcquisition, VoicePersonaSelection],
            Render => &[HyperframePrepare],
            RenderReview => &[Render],
            ManualEdit => &[HyperframePrepare],
            Metadata => &[Script, Render],
            Thumbnail => &[Metadata],
            PublishingReview => &[Metadata, Thumbnail, Render],
            FinalPublishingApproval => &[PublishingReview],
            Upload => &[FinalPublishingApproval, Render, Metadata, Thumbnail],
            PublicationConfirmation => &[Upload],
        }
    }

    /// Final approval cannot be skipped or bypassed under any profile.
    pub fn never_skippable(&self) -> bool {
        matches!(
            self,
            StageId::JobCreation
                | StageId::FinalPublishingApproval
                | StageId::Upload
                | StageId::PublicationConfirmation
        )
    }

    /// Stages a user may skip explicitly. Sensitive jobs may not skip reviews.
    pub fn skippable(&self) -> bool {
        use StageId::*;
        matches!(
            self,
            ResearchReview
                | ScriptReview
                | VoiceSample
                | SampleReview
                | NarrationReview
                | AssetDiscovery
                | AssetReview
                | AssetAcquisition
                | RenderReview
                | ManualEdit
                | PublishingReview
        )
    }
}

impl fmt::Display for StageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

impl FromStr for StageId {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        StageId::parse(s).ok_or_else(|| format!("unknown stage: {s}"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalProfile {
    Strict,
    Balanced,
    Autonomous,
}

impl ApprovalProfile {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "strict" => Some(Self::Strict),
            "balanced" => Some(Self::Balanced),
            "autonomous" => Some(Self::Autonomous),
            _ => None,
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Strict => "strict",
            Self::Balanced => "balanced",
            Self::Autonomous => "autonomous",
        }
    }
}

/// Policy decision for whether a stage requires a human. `sensitive` escalates to Strict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HumanRequirement {
    AlwaysHuman,
    Human,
    Auto,
    ManualStep,
    SkipIfDisabled,
}

pub fn human_requirement(
    stage: StageId,
    profile: ApprovalProfile,
    sensitive: bool,
    asset_review_human: bool,
    manual_edit_enabled: bool,
) -> HumanRequirement {
    use StageId::*;
    let effective = if sensitive { ApprovalProfile::Strict } else { profile };
    match stage {
        FinalPublishingApproval => HumanRequirement::AlwaysHuman,
        ResearchReview | ScriptReview | RenderReview => match effective {
            ApprovalProfile::Strict | ApprovalProfile::Balanced => HumanRequirement::Human,
            ApprovalProfile::Autonomous => HumanRequirement::Auto,
        },
        SampleReview | NarrationReview | PublishingReview => match effective {
            ApprovalProfile::Strict => HumanRequirement::Human,
            _ => HumanRequirement::Auto,
        },
        AssetReview => match effective {
            ApprovalProfile::Strict => HumanRequirement::Human,
            _ if asset_review_human => HumanRequirement::Human,
            _ => HumanRequirement::Auto,
        },
        ManualEdit => {
            if effective == ApprovalProfile::Autonomous || !manual_edit_enabled {
                HumanRequirement::SkipIfDisabled
            } else {
                HumanRequirement::ManualStep
            }
        }
        _ => HumanRequirement::Auto,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Draft,
    Running,
    Paused,
    WaitingApproval,
    WaitingManual,
    Completed,
    Failed,
    Cancelled,
    Archived,
}

impl JobState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::WaitingApproval => "waiting_approval",
            Self::WaitingManual => "waiting_manual",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Archived => "archived",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "draft" => Self::Draft,
            "running" => Self::Running,
            "paused" => Self::Paused,
            "waiting_approval" => Self::WaitingApproval,
            "waiting_manual" => Self::WaitingManual,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            "archived" => Self::Archived,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageState {
    Pending,
    Running,
    AwaitingApproval,
    AwaitingManual,
    Completed,
    Failed,
    Skipped,
    Rejected,
    Cancelled,
}

impl StageState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::AwaitingApproval => "awaiting_approval",
            Self::AwaitingManual => "awaiting_manual",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::Rejected => "rejected",
            Self::Cancelled => "cancelled",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "pending" => Self::Pending,
            "running" => Self::Running,
            "awaiting_approval" => Self::AwaitingApproval,
            "awaiting_manual" => Self::AwaitingManual,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "skipped" => Self::Skipped,
            "rejected" => Self::Rejected,
            "cancelled" => Self::Cancelled,
            _ => return None,
        })
    }
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Skipped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn final_approval_is_always_human() {
        for profile in [ApprovalProfile::Strict, ApprovalProfile::Balanced, ApprovalProfile::Autonomous] {
            for sensitive in [false, true] {
                assert_eq!(
                    human_requirement(StageId::FinalPublishingApproval, profile, sensitive, false, true),
                    HumanRequirement::AlwaysHuman
                );
            }
        }
        assert!(!StageId::FinalPublishingApproval.skippable());
        assert!(StageId::FinalPublishingApproval.never_skippable());
    }

    #[test]
    fn sensitive_escalates_to_strict() {
        assert_eq!(
            human_requirement(StageId::SampleReview, ApprovalProfile::Autonomous, true, false, true),
            HumanRequirement::Human
        );
        assert_eq!(
            human_requirement(StageId::SampleReview, ApprovalProfile::Autonomous, false, false, true),
            HumanRequirement::Auto
        );
    }

    #[test]
    fn stage_count_is_24() {
        assert_eq!(ALL_STAGES.len(), 24);
        assert_eq!(ALL_STAGES.last().unwrap().ordinal(), 23);
    }
}
