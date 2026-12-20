//! Distribution-selected first-use rules. No I/O, authority or project code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectProfile {
    Godot,
    WebApi,
    Music,
    Blank,
}

impl ProjectProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Godot => "godot",
            Self::WebApi => "web-api",
            Self::Music => "music",
            Self::Blank => "blank",
        }
    }

    pub fn from_override(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "godot" => Some(Self::Godot),
            "web" | "web-api" | "api" | "code" => Some(Self::WebApi),
            "music" | "songs" => Some(Self::Music),
            "blank" | "minimal" => Some(Self::Blank),
            _ => None,
        }
    }
}

pub struct Plan {
    pub profile: ProjectProfile,
    pub goal: Option<&'static str>,
    pub plugins: &'static [&'static str],
    pub web: Option<&'static str>,
}

pub trait Planner {
    fn infer(&self, markers: &[&str]) -> ProjectProfile;
    fn question(&self, markers: &[&str]) -> Option<&'static str>;
    fn propose(&self, profile: ProjectProfile, answer: Option<&str>) -> Option<Plan>;
}

pub struct Standard;
impl Planner for Standard {
    fn infer(&self, markers: &[&str]) -> ProjectProfile {
        if markers.contains(&"project.godot") {
            ProjectProfile::Godot
        } else if markers
            .iter()
            .any(|m| !matches!(*m, "text files" | "charts/*.txt"))
        {
            ProjectProfile::WebApi
        } else if !markers.is_empty() {
            ProjectProfile::Music
        } else {
            ProjectProfile::Blank
        }
    }

    fn question(&self, markers: &[&str]) -> Option<&'static str> {
        markers.contains(&"charts/*.txt").then_some(
            "Goal for this project? edit (local editor and preview), stage (also Stage controls and optional Claude integration), code (terminal only), or blank",
        )
    }

    fn propose(&self, profile: ProjectProfile, answer: Option<&str>) -> Option<Plan> {
        use ProjectProfile::*;
        let (profile, goal) = match answer {
            Some("stage") => (Music, Some("stage")),
            Some("edit") => (Music, Some("edit")),
            Some("code") => (WebApi, Some("code")),
            Some("blank") => (Blank, Some("blank")),
            Some(_) => return None,
            None => (profile, None),
        };
        let plugins: &[_] = match (profile, goal) {
            (Music, Some("stage")) => &[
                "song-to-html",
                "songbook-web",
                "api-http-ws",
                "adaptation-stage",
                "agent-claude-code",
                "budget-default",
                "mcp-server",
            ],
            (Music, _) => &["song-to-html", "songbook-web", "api-http-ws"],
            _ => &[],
        };
        Some(Plan {
            profile,
            goal,
            plugins,
            web: (profile == Music).then_some("songbook-web"),
        })
    }
}
