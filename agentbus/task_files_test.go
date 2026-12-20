package main

import (
	"encoding/binary"
	"encoding/json"
	"errors"
	"io"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"syscall"
	"testing"
	"unsafe"
)

// taskFileWrite creates fixture files without hiding a failed setup operation.
func taskFileWrite(t *testing.T, path, text string) {
	t.Helper()
	if err := os.WriteFile(path, []byte(text), 0600); err != nil {
		t.Fatal(err)
	}
}

func TestTaskFileOpenRejectsEscapingAndNonregularPaths(t *testing.T) {
	for _, kind := range []string{"file-link", "parent-link", "root-link", "traversal", "absolute", "directory", "fifo"} {
		t.Run(kind, func(t *testing.T) {
			base := t.TempDir()
			root := filepath.Join(base, "task")
			if err := os.Mkdir(root, 0700); err != nil {
				t.Fatal(err)
			}
			outside := t.TempDir()
			victim := filepath.Join(outside, "victim")
			taskFileWrite(t, victim, "secret")
			name := "entry"
			switch kind {
			case "file-link":
				taskFileLink(t, victim, filepath.Join(root, name))
			case "parent-link":
				taskFileLink(t, outside, filepath.Join(root, "nested"))
				name = "nested/victim"
			case "root-link":
				link := filepath.Join(root, "link")
				taskFileLink(t, outside, link)
				root, name = link, "victim"
			case "traversal":
				// Use a sibling whose location is certain, independent of TempDir naming.
				taskFileWrite(t, filepath.Join(filepath.Dir(root), "escape"), "secret")
				name = "../escape"
			case "absolute":
				name = victim
			case "directory":
				if err := os.Mkdir(filepath.Join(root, name), 0700); err != nil {
					t.Fatal(err)
				}
			case "fifo":
				if err := syscall.Mkfifo(filepath.Join(root, name), 0600); err != nil {
					t.Fatal(err)
				}
			}
			f, err := openTaskFile(root, name, os.O_RDONLY|syscall.O_NONBLOCK)
			if err == nil {
				if closeErr := f.Close(); closeErr != nil {
					t.Fatal(closeErr)
				}
				t.Fatalf("opened unsafe task file: %s", kind)
			}
			if !errors.Is(err, ErrStorage) {
				t.Fatalf("untyped task-file failure: %v", err)
			}
		})
	}
}

// Landlock syscall numbers, rule type and access bits used by the sandbox tests.
const (
	// testSysLandlockCreateRuleset is the landlock_create_ruleset(2) syscall number.
	testSysLandlockCreateRuleset = 444
	// testSysLandlockAddRule is the landlock_add_rule(2) syscall number.
	testSysLandlockAddRule = 445
	// testSysLandlockRestrictSelf is the landlock_restrict_self(2) syscall number.
	testSysLandlockRestrictSelf = 446
	// testPRSetNoNewPrivs is the PR_SET_NO_NEW_PRIVS value for prctl(2).
	testPRSetNoNewPrivs = 38
	// testLandlockRuleTypePathBeneath is LANDLOCK_RULE_PATH_BENEATH, the path rule type.
	testLandlockRuleTypePathBeneath = 1
	// testLandlockAccessReadFile is LANDLOCK_ACCESS_FS_READ_FILE, the right to open a file for reading.
	testLandlockAccessReadFile = 1 << 2
	// testLandlockAccessReadDir is LANDLOCK_ACCESS_FS_READ_DIR, the right to open a directory for reading.
	testLandlockAccessReadDir = 1 << 3
)

// applyLandlockReadOnly restricts the calling thread to reading files and directories beneath dir.
// It returns the raw errno when the kernel cannot apply Landlock; the caller decides to skip.
func applyLandlockReadOnly(dir string) error {
	if _, _, errno := syscall.Syscall6(syscall.SYS_PRCTL, testPRSetNoNewPrivs, 1, 0, 0, 0, 0); errno != 0 {
		return errno
	}
	access := uint64(testLandlockAccessReadFile | testLandlockAccessReadDir)
	ruleset, _, errno := syscall.Syscall(
		testSysLandlockCreateRuleset,
		uintptr(unsafe.Pointer(&access)), // #nosec G103 -- the kernel ABI takes a pointer to the handled-access mask.
		8,
		0,
	)
	if errno != 0 {
		return errno
	}
	rulesetFd := int(ruleset)
	parent, err := os.Open(dir) // #nosec G304 -- dir is a test-owned temporary directory.
	if err != nil {
		return errors.Join(err, syscall.Close(rulesetFd))
	}
	// The kernel's landlock_path_beneath_attr is packed: a u64 allowed_access followed by an s32 parent_fd, 12 bytes.
	var rule [12]byte
	binary.LittleEndian.PutUint64(rule[:8], access)
	binary.LittleEndian.PutUint32(rule[8:], uint32(parent.Fd())) // #nosec G115 -- a descriptor fits in the kernel's s32 parent_fd field.
	_, _, errno = syscall.Syscall6(
		testSysLandlockAddRule,
		uintptr(rulesetFd),
		testLandlockRuleTypePathBeneath,
		uintptr(unsafe.Pointer(&rule)), // #nosec G103 -- the kernel ABI takes a pointer to the packed rule attribute.
		0,
		0,
		0,
	)
	if errno != 0 {
		return errors.Join(errno, parent.Close(), syscall.Close(rulesetFd))
	}
	_, _, errno = syscall.Syscall(testSysLandlockRestrictSelf, uintptr(rulesetFd), 0, 0)
	closeErr := errors.Join(parent.Close(), syscall.Close(rulesetFd))
	if errno != 0 {
		return errors.Join(errno, closeErr)
	}
	return closeErr
}

// landlockUnsupported reports whether err is the kernel's answer for a missing or disabled Landlock.
func landlockUnsupported(err error) bool {
	return errors.Is(err, syscall.ENOSYS) || errors.Is(err, syscall.EOPNOTSUPP)
}

func TestTaskFileOpensWhereRootIsNotReadable(t *testing.T) {
	base := t.TempDir()
	taskDir := filepath.Join(base, "task")
	if err := os.Mkdir(taskDir, 0700); err != nil {
		t.Fatal(err)
	}
	taskFileWrite(t, filepath.Join(taskDir, "note.md"), "inside landlock")
	result := make(chan error, 1)
	var data []byte
	go func() {
		runtime.LockOSThread()
		if err := applyLandlockReadOnly(base); err != nil {
			result <- err
			return
		}
		got, serr := readTaskFile(taskDir, "note.md")
		if serr != nil {
			result <- serr.asError()
			return
		}
		data = got
		result <- nil
	}()
	err := <-result
	if landlockUnsupported(err) {
		t.Skipf("landlock is not available: %v", err)
	}
	if err != nil {
		t.Fatalf("readTaskFile under landlock: %v", err)
	}
	if string(data) != "inside landlock" {
		t.Fatalf("readTaskFile under landlock = %q; want %q", data, "inside landlock")
	}
}

func TestTaskFileCreatesMissingPartsWhereRootIsNotReadable(t *testing.T) {
	base := t.TempDir()
	target := filepath.Join(base, "task", "nested", "note.md")
	result := make(chan error, 1)
	go func() {
		runtime.LockOSThread()
		if err := applyLandlockReadOnly(base); err != nil {
			result <- err
			return
		}
		if serr := writeTaskFile(target, "inside landlock", os.O_TRUNC); serr != nil {
			result <- serr.asError()
			return
		}
		result <- nil
	}()
	err := <-result
	if landlockUnsupported(err) {
		t.Skipf("landlock is not available: %v", err)
	}
	if err != nil {
		t.Fatalf("writeTaskFile under landlock: %v", err)
	}
	got, err := os.ReadFile(target) // #nosec G304 -- the target is created inside a test-owned temporary directory.
	if err != nil {
		t.Fatal(err)
	}
	if string(got) != "inside landlock" {
		t.Fatalf("written task file = %q; want %q", got, "inside landlock")
	}
}

func TestTaskFileStillRefusesASymlinkInTheMiddle(t *testing.T) {
	base := t.TempDir()
	outside := filepath.Join(base, "outside")
	if err := os.Mkdir(outside, 0700); err != nil {
		t.Fatal(err)
	}
	taskFileWrite(t, filepath.Join(outside, "note.md"), "secret")
	taskDir := filepath.Join(base, "task")
	if err := os.Mkdir(taskDir, 0700); err != nil {
		t.Fatal(err)
	}
	taskFileLink(t, outside, filepath.Join(taskDir, "middle"))
	_, err := readTaskFile(filepath.Join(taskDir, "middle"), "note.md")
	if err == nil {
		t.Fatal("readTaskFile followed a symlinked middle directory")
	}
	// openat2 with RESOLVE_NO_SYMLINKS returns ELOOP; the ENOSYS fallback's
	// O_DIRECTORY|O_NOFOLLOW refuses a symlink with ENOTDIR.
	if !errors.Is(err, syscall.ELOOP) && !errors.Is(err, syscall.ENOTDIR) {
		t.Fatalf("readTaskFile through a symlink = %v; want ELOOP or ENOTDIR", err)
	}
}

func TestTaskFileFallbackWalkOpensAndCreatesDirectories(t *testing.T) {
	base := t.TempDir()
	existing := filepath.Join(base, "existing")
	if err := os.Mkdir(existing, 0700); err != nil {
		t.Fatal(err)
	}
	relative, err := filepath.Rel(base, existing)
	if err != nil {
		t.Fatal(err)
	}
	root, err := os.Open(base) // #nosec G304 -- base is a test-owned temporary directory.
	if err != nil {
		t.Fatal(err)
	}
	dir, serr := walkTaskDirectory(root, relative, existing, false)
	if serr != nil {
		t.Fatalf("fallback walk on an existing directory: %v", serr)
	}
	if err := dir.Close(); err != nil {
		t.Fatal(err)
	}

	missing := filepath.Join(base, "new", "nested")
	relative, err = filepath.Rel(base, missing)
	if err != nil {
		t.Fatal(err)
	}
	root, err = os.Open(base) // #nosec G304 -- base is a test-owned temporary directory.
	if err != nil {
		t.Fatal(err)
	}
	dir, serr = walkTaskDirectory(root, relative, missing, true)
	if serr != nil {
		t.Fatalf("fallback walk creating missing directories: %v", serr)
	}
	if err := dir.Close(); err != nil {
		t.Fatal(err)
	}
	info, err := os.Stat(missing)
	if err != nil {
		t.Fatal(err)
	}
	if !info.IsDir() {
		t.Fatalf("fallback walk created %s as a non-directory", missing)
	}
}

func TestTaskFileFallbackWalkRefusesASymlink(t *testing.T) {
	base := t.TempDir()
	outside := filepath.Join(base, "outside")
	if err := os.Mkdir(outside, 0700); err != nil {
		t.Fatal(err)
	}
	taskDir := filepath.Join(base, "task")
	if err := os.Mkdir(taskDir, 0700); err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(taskDir, "middle")
	taskFileLink(t, outside, path)
	relative, err := filepath.Rel(base, path)
	if err != nil {
		t.Fatal(err)
	}
	root, err := os.Open(base) // #nosec G304 -- base is a test-owned temporary directory.
	if err != nil {
		t.Fatal(err)
	}
	dir, serr := walkTaskDirectory(root, relative, path, false)
	if serr == nil {
		if err := dir.Close(); err != nil {
			t.Fatal(err)
		}
		t.Fatal("fallback walk followed a symlinked middle directory")
	}
	if !errors.Is(serr, syscall.ENOTDIR) && !errors.Is(serr, syscall.ELOOP) {
		t.Fatalf("fallback walk through a symlink = %v; want ENOTDIR or ELOOP", serr)
	}
}

// taskFileLink installs an attacker-controlled symlink in a temporary task.
func taskFileLink(t *testing.T, target, path string) {
	t.Helper()
	if err := os.Symlink(target, path); err != nil {
		t.Fatal(err)
	}
}

func TestTaskFileInvestigationRejectsSymlinkComponents(t *testing.T) {
	for _, component := range []string{"file", "investigations", "task"} {
		t.Run(component, func(t *testing.T) {
			captureLogs(t)
			b := newBus(t)
			s := server(b, "requester")
			outside := t.TempDir()
			victim := filepath.Join(outside, "inv-1.md")
			taskFileWrite(t, victim, "untouched\n")
			task := filepath.Join(s.tasksDir, s.info.Task)
			if err := os.MkdirAll(filepath.Dir(task), 0700); err != nil {
				t.Fatal(err)
			}
			switch component {
			case "task":
				taskFileLink(t, outside, task)
				if err := os.Mkdir(filepath.Join(outside, "investigations"), 0700); err != nil {
					t.Fatal(err)
				}
				victim = filepath.Join(outside, "investigations", "inv-1.md")
				taskFileWrite(t, victim, "untouched\n")
			case "investigations":
				if err := os.Mkdir(task, 0700); err != nil {
					t.Fatal(err)
				}
				taskFileLink(t, outside, filepath.Join(task, "investigations"))
			case "file":
				if err := os.MkdirAll(filepath.Join(task, "investigations"), 0700); err != nil {
					t.Fatal(err)
				}
				taskFileLink(t, victim, filepath.Join(task, "investigations", "inv-1.md"))
			}
			if _, err := s.requestInvestigationKind("untrusted question", "context", false, "question", ""); err != nil {
				t.Fatal(err)
			}
			got, err := os.ReadFile(victim) // #nosec G304 -- the target is created inside a test-owned temporary directory.
			if err != nil {
				t.Fatal(err)
			}
			if string(got) != "untouched\n" {
				t.Fatalf("investigation appended outside task through %s: %q", component, got)
			}
		})
	}
}

func TestTaskFileLongRunDoesNotDiscloseSymlinkTarget(t *testing.T) {
	for _, component := range []string{"file", "task"} {
		t.Run(component, func(t *testing.T) {
			captureLogs(t)
			s := server(newBus(t), "reader")
			outside := t.TempDir()
			taskFileWrite(t, filepath.Join(outside, "long-run"), "private-host-data")
			s.taskDir = filepath.Join(t.TempDir(), "task")
			if component == "task" {
				taskFileLink(t, outside, s.taskDir)
			} else {
				if err := os.Mkdir(s.taskDir, 0700); err != nil {
					t.Fatal(err)
				}
				taskFileLink(t, filepath.Join(outside, "long-run"), filepath.Join(s.taskDir, "long-run"))
			}
			got, err := s.call("list_agents", nil)
			if err != nil {
				t.Fatal(err)
			}
			if strings.Contains(got, "private-host-data") {
				t.Fatalf("MCP response disclosed a host file: %q", got)
			}
		})
	}
}

func TestTaskFileNormalizerDoesNotOverwriteSymlinkTarget(t *testing.T) {
	captureLogs(t)
	victim := filepath.Join(t.TempDir(), "host-file")
	taskFileWrite(t, victim, "untouched")
	mark := filepath.Join(t.TempDir(), "long-run")
	taskFileLink(t, victim, mark)
	n := normalizer{enc: json.NewEncoder(io.Discard), longRunSteps: 1, longRunFlag: mark}
	n.countStep()
	got, err := os.ReadFile(victim) // #nosec G304 -- the target is created inside a test-owned temporary directory.
	if err != nil {
		t.Fatal(err)
	}
	if string(got) != "untouched" {
		t.Fatalf("normalizer overwrote host file: %q", got)
	}
}
