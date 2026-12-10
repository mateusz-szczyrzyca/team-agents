//! Worktree identity validation against isolated, independently recorded metadata.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use super::{BoundaryError, BoundaryIssue, WorktreeGitIdentity, WorktreeGitPaths};

fn absolute(path: &Path) -> agent_core::config::AbsolutePath {
    path.to_str().unwrap().parse().unwrap()
}

fn identity(root: &Path) -> WorktreeGitIdentity {
    let worktree = root.join("worktree");
    let common = root.join("common");
    let admin = common.join("worktrees/task");
    fs::create_dir_all(&worktree).unwrap();
    fs::create_dir_all(&admin).unwrap();
    fs::write(worktree.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
    WorktreeGitIdentity::from_paths(WorktreeGitPaths {
        worktree: absolute(&worktree),
        admin: absolute(&admin),
        common: absolute(&common),
    })
}

#[test]
fn validates_absolute_and_relative_gitdir_pointers_with_empty_or_missing_attributes() {
    for relative in [false, true] {
        for attributes in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let binding = identity(temp.path());
            if relative {
                fs::write(temp.path().join("worktree/.git"), b"gitdir: ../common/worktrees/task\n").unwrap();
            }
            if attributes {
                fs::create_dir(temp.path().join("common/info")).unwrap();
                fs::write(temp.path().join("common/info/attributes"), b"").unwrap();
            }
            binding.validate().unwrap();
        }
    }
}

#[test]
fn refuses_redirected_malformed_oversized_and_nonregular_git_pointers() {
    for (fixture, expected) in [
        ("wrong", BoundaryIssue::WrongTarget),
        ("malformed", BoundaryIssue::InvalidPointer),
        ("non-utf8", BoundaryIssue::WrongTarget),
        ("oversized", BoundaryIssue::TooLarge),
        ("directory", BoundaryIssue::NotRegular),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let binding = identity(temp.path());
        let pointer = temp.path().join("worktree/.git");
        match fixture {
            "wrong" => fs::write(&pointer, b"gitdir: /different/admin\n").unwrap(),
            "malformed" => fs::write(&pointer, b"not a git pointer\n").unwrap(),
            "non-utf8" => fs::write(&pointer, b"gitdir: \xff\n").unwrap(),
            "oversized" => fs::write(&pointer, vec![b'x'; 4097]).unwrap(),
            "directory" => {
                fs::remove_file(&pointer).unwrap();
                fs::create_dir(&pointer).unwrap();
            }
            _ => panic!("unknown fixture"),
        }

        let result = binding.validate();

        assert!(matches!(result, Err(BoundaryError::Refused { path, issue }) if path == pointer && issue == expected));
    }
}

#[test]
fn refuses_symlinks_in_pointer_and_all_recorded_directory_paths() {
    for relative in [
        "worktree/.git",
        "worktree",
        "common/worktrees/task",
        "common/worktrees",
        "common",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let binding = identity(temp.path());
        let path = temp.path().join(relative);
        let target = temp.path().join("redirected");
        fs::rename(&path, &target).unwrap();
        symlink(&target, &path).unwrap();

        let result = binding.validate();

        assert!(
            matches!(result, Err(BoundaryError::Inspect { source, .. }) if matches!(source.raw_os_error(), Some(20 | 40)))
        );
    }
}

#[test]
fn refuses_common_attributes_and_symlinks_without_following_them() {
    for fixture in ["nonempty", "directory", "symlink", "info-symlink"] {
        let temp = tempfile::tempdir().unwrap();
        let binding = identity(temp.path());
        let info = temp.path().join("common/info");
        let attributes = info.join("attributes");
        fs::create_dir(&info).unwrap();
        match fixture {
            "nonempty" => fs::write(&attributes, b"* filter=command\n").unwrap(),
            "directory" => fs::create_dir(&attributes).unwrap(),
            "symlink" => symlink(temp.path().join("absent"), &attributes).unwrap(),
            "info-symlink" => {
                fs::rename(&info, temp.path().join("elsewhere")).unwrap();
                symlink(temp.path().join("elsewhere"), &info).unwrap();
            }
            _ => panic!("unknown fixture"),
        }

        let result = binding.validate();

        match fixture {
            "nonempty" => assert!(
                matches!(result, Err(BoundaryError::Refused { path, issue: BoundaryIssue::AttributesPresent }) if path == attributes)
            ),
            "directory" => assert!(
                matches!(result, Err(BoundaryError::Refused { path, issue: BoundaryIssue::NotRegular }) if path == attributes)
            ),
            "symlink" | "info-symlink" => assert!(
                matches!(result, Err(BoundaryError::Inspect { source, .. }) if matches!(source.raw_os_error(), Some(20 | 40)))
            ),
            _ => panic!("unknown fixture"),
        }
    }
}

#[test]
fn refuses_a_changed_pointer_on_the_next_validation() {
    let temp = tempfile::tempdir().unwrap();
    let binding = identity(temp.path());
    binding.validate().unwrap();
    let pointer = temp.path().join("worktree/.git");
    fs::write(&pointer, b"gitdir: /redirected\n").unwrap();

    let result = binding.validate();

    assert!(
        matches!(result, Err(BoundaryError::Refused { path, issue: BoundaryIssue::WrongTarget }) if path == pointer)
    );
}

#[test]
fn refuses_parent_traversal_in_each_recorded_directory() {
    for component in [0, 1, 2] {
        let temp = tempfile::tempdir().unwrap();
        let binding = identity(temp.path());
        let worktree = if component == 0 {
            absolute(&temp.path().join("worktree/../worktree"))
        } else {
            binding.worktree.clone()
        };
        let admin = if component == 1 {
            absolute(&temp.path().join("common/worktrees/../worktrees/task"))
        } else {
            binding.admin.clone()
        };
        let common = if component == 2 {
            absolute(&temp.path().join("common/../common"))
        } else {
            binding.common.clone()
        };
        let expected = [&worktree, &admin, &common][component].as_path().to_owned();
        let binding = WorktreeGitIdentity::from_paths(WorktreeGitPaths {
            worktree,
            admin,
            common,
        });

        let result = binding.validate();

        assert!(
            matches!(result, Err(BoundaryError::Refused { path, issue: BoundaryIssue::InvalidPath }) if path == expected)
        );
    }
}

#[test]
fn refuses_gitdir_parent_steps_after_unverified_components() {
    for component in ["evil_symlink", "missing", "directory"] {
        for absolute_target in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let binding = identity(temp.path());
            let worktree = temp.path().join("worktree");
            if component == "evil_symlink" {
                symlink(temp.path(), worktree.join(component)).unwrap();
            } else if component == "directory" {
                fs::create_dir(worktree.join(component)).unwrap();
            }
            let target = format!("{component}/../../common/worktrees/task");
            let target = if absolute_target {
                worktree.join(target)
            } else {
                target.into()
            };
            let pointer = worktree.join(".git");
            fs::write(&pointer, format!("gitdir: {}\n", target.display())).unwrap();

            let result = binding.validate();

            assert!(
                matches!(result, Err(BoundaryError::Refused { path, issue: BoundaryIssue::InvalidPointer }) if path == pointer)
            );
        }
    }
}
