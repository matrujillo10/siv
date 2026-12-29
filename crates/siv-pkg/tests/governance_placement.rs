use siv_pkg::{PkgError, load_project, load_ruleset_package};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_PROJECT: AtomicU64 = AtomicU64::new(0);

struct Project(PathBuf);

impl Project {
    fn new() -> Self {
        let id = NEXT_PROJECT.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir().join(format!("siv-policy-{}-{id}", std::process::id()));
        fs::create_dir_all(base.join("siv")).unwrap();
        fs::write(base.join("siv/deps.toml"), "").unwrap();
        fs::write(base.join("siv/binder.siv"), "binder app {}").unwrap();
        Self(base)
    }

    fn write(&self, path: &str, content: &str) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn loads_only_one_declaration_in_consumer_policy_file() {
    let project = Project::new();
    assert!(load_project(project.path()).unwrap().governance.is_none());

    project.write("siv/governance.siv", "governance app {}");
    let policy = load_project(project.path()).unwrap().governance.unwrap();
    assert_eq!(policy.name, "app");

    project.write(
        "siv/governance.siv",
        "governance app {} governance alternate {}",
    );
    assert!(matches!(
        load_project(project.path()),
        Err(PkgError::InvalidGovernanceFile(_))
    ));
    project.write("siv/governance.siv", "// Missing declaration");
    assert!(matches!(
        load_project(project.path()),
        Err(PkgError::InvalidGovernanceFile(_))
    ));
}

#[test]
fn rejects_misplaced_governance_in_project_files() {
    let project = Project::new();
    project.write("siv/unused.siv", "// governance comment\ngovernance app {}");
    assert!(matches!(
        load_project(project.path()),
        Err(PkgError::MisplacedGovernance { .. })
    ));

    project.write("siv/unused.siv", "// governance comment");
    project.write("siv/binder.siv", "binder app {} governance app {}");
    assert!(matches!(
        load_project(project.path()),
        Err(PkgError::MisplacedGovernance { .. })
    ));
}

#[test]
fn rejects_governance_in_ruleset_dependencies() {
    let project = Project::new();
    project.write(
        "pkg/siv.ruleset.toml",
        r#"
          [package]
          name = "pkg"
          version = "0.1.0"

          [ruleset]
          metamodel = "metamodel.siv"
        "#,
    );
    project.write("pkg/metamodel.siv", "governance package {}");
    assert!(matches!(
        load_ruleset_package(&project.path().join("pkg")),
        Err(PkgError::MisplacedGovernance { .. })
    ));

    project.write("pkg/metamodel.siv", "");
    project.write("pkg/governance.siv", "governance package {}");
    assert!(matches!(
        load_ruleset_package(&project.path().join("pkg")),
        Err(PkgError::MisplacedGovernance { .. })
    ));
}
