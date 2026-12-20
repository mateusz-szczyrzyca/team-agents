package main

import (
	"errors"
	"io"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"unsafe"
)

// openAt2Syscall is the openat2(2) syscall number on amd64 and arm64.
const openAt2Syscall = 437

// openAtFDCWD is AT_FDCWD: resolve a relative path against the current working directory.
const openAtFDCWD = -100

// openHowSize is sizeof(struct open_how), the 24-byte structure openat2(2) expects.
const openHowSize = 24

// openHowResolveNoSymlinks is RESOLVE_NO_SYMLINKS: refuse symlinks in every path component.
const openHowResolveNoSymlinks = 0x04

// openHow is the open_how structure passed to openat2(2).
type openHow struct {
	// flags are the open(2) flags, with O_CLOEXEC added by openNoSymlinks.
	flags uint64
	// mode is the permission mask for O_CREAT; unused here and left zero.
	mode uint64
	// resolve is the RESOLVE_* mask restricting path resolution.
	resolve uint64
}

// openNoSymlinks opens path with openat2(2), refusing symlinks in every component.
// It returns a descriptor with O_CLOEXEC set, or ENOSYS when the kernel lacks openat2(2).
func openNoSymlinks(path string, flags int) (int, error) {
	how := openHow{
		flags:   uint64(flags) | uint64(syscall.O_CLOEXEC), // #nosec G115 -- callers pass non-negative open(2) flag bits.
		resolve: openHowResolveNoSymlinks,
	}
	pathPtr, err := syscall.BytePtrFromString(path)
	if err != nil {
		return -1, err
	}
	dirfd := openAtFDCWD
	fd, _, errno := syscall.Syscall6(
		openAt2Syscall,
		uintptr(dirfd),
		uintptr(unsafe.Pointer(pathPtr)), // #nosec G103 -- the kernel ABI takes a pointer to the NUL-terminated path.
		uintptr(unsafe.Pointer(&how)),    // #nosec G103 -- the kernel ABI takes a pointer to the open_how structure.
		openHowSize,
		0,
		0,
	)
	if errno != 0 {
		return -1, errno
	}
	return int(fd), nil
}

// openNoSymlinksDirectory opens an existing directory without following symlinks.
func openNoSymlinksDirectory(path string) (*os.File, error) {
	fd, err := openNoSymlinks(path, syscall.O_RDONLY|syscall.O_DIRECTORY)
	if err != nil {
		return nil, err
	}
	return os.NewFile(uintptr(fd), path), nil
}

// closeTaskFile preserves an earlier failure and reports a secondary cleanup failure.
func closeTaskFile(f *os.File, serr **StorageError) {
	if err := f.Close(); err != nil {
		e := storageErr(err, "cannot close task path %s", f.Name())
		if *serr == nil {
			*serr = e
		} else {
			// Cleanup cannot replace the failure which caused this operation to stop.
			warnSideEffect("close task path after failure", e)
		}
	}
}

// openTaskDirectory resolves the whole path with openat2 and RESOLVE_NO_SYMLINKS, so no
// ancestor is opened for traversal alone and symlinks anywhere in the path fail with ELOOP.
// Kernels without openat2 fall back to walking every component from / with O_NOFOLLOW.
func openTaskDirectory(path string, create bool) (dir *os.File, serr *StorageError) {
	absolute, err := filepath.Abs(path)
	if err != nil {
		return nil, storageErr(err, "cannot resolve task directory %s", path)
	}
	dir, openErr := openNoSymlinksDirectory(absolute)
	if openErr == nil {
		return dir, nil
	}
	if errors.Is(openErr, syscall.ENOSYS) {
		return openTaskDirectoryFromRoot(absolute, path, create)
	}
	if !create || !errors.Is(openErr, syscall.ENOENT) {
		return nil, storageErr(openErr, "cannot open task directory %s", path)
	}
	return createTaskDirectory(absolute, path)
}

// createTaskDirectory opens the deepest existing ancestor of absolute without symlinks,
// then creates and opens each missing component with Mkdirat and O_NOFOLLOW.
func createTaskDirectory(absolute, path string) (*os.File, *StorageError) {
	missing := []string{filepath.Base(absolute)}
	for candidate := filepath.Dir(absolute); ; candidate = filepath.Dir(candidate) {
		dir, openErr := openNoSymlinksDirectory(candidate)
		if openErr == nil {
			return createMissingDirectories(dir, missing, path)
		}
		if !errors.Is(openErr, syscall.ENOENT) {
			return nil, storageErr(openErr, "cannot open task directory %s", path)
		}
		parent := filepath.Dir(candidate)
		if parent == candidate {
			return nil, storageErr(openErr, "cannot open task directory %s", path)
		}
		missing = append(missing, filepath.Base(candidate))
	}
}

// createMissingDirectories creates and opens the collected missing components under dir,
// in top-down order, refusing symlinks in each newly opened directory.
func createMissingDirectories(dir *os.File, missing []string, path string) (*os.File, *StorageError) {
	var serr *StorageError
	for i := len(missing) - 1; i >= 0; i-- {
		part := missing[i]
		if mkErr := syscall.Mkdirat(int(dir.Fd()), part, 0700); mkErr != nil && !errors.Is(mkErr, syscall.EEXIST) {
			serr = storageErr(mkErr, "cannot create task directory %s", path)
			closeTaskFile(dir, &serr)
			return nil, serr
		}
		next, openErr := syscall.Openat(int(dir.Fd()), part, syscall.O_RDONLY|syscall.O_DIRECTORY|syscall.O_NOFOLLOW|syscall.O_CLOEXEC, 0)
		if openErr != nil {
			serr = storageErr(openErr, "cannot open task directory %s", path)
			closeTaskFile(dir, &serr)
			return nil, serr
		}
		child := os.NewFile(uintptr(next), filepath.Join(dir.Name(), part))
		closeTaskFile(dir, &serr)
		if serr != nil {
			closeTaskFile(child, &serr)
			return nil, serr
		}
		dir = child
	}
	return dir, nil
}

// openTaskDirectoryFromRoot pins every ancestor with O_NOFOLLOW, starting from /.
// It is the fallback for kernels whose openat2 returns ENOSYS.
func openTaskDirectoryFromRoot(absolute, path string, create bool) (*os.File, *StorageError) {
	fd, err := syscall.Open("/", syscall.O_RDONLY|syscall.O_DIRECTORY|syscall.O_CLOEXEC, 0)
	if err != nil {
		return nil, storageErr(err, "cannot open task filesystem root")
	}
	root := os.NewFile(uintptr(fd), "/")
	return walkTaskDirectory(root, strings.TrimPrefix(absolute, "/"), path, create)
}

// walkTaskDirectory pins every relative component beneath root with O_NOFOLLOW,
// creating missing components when create is true. It consumes root.
func walkTaskDirectory(root *os.File, relative, path string, create bool) (dir *os.File, serr *StorageError) {
	dir = root
	for _, part := range strings.Split(relative, "/") {
		if part == "" {
			continue
		}
		next, openErr := syscall.Openat(int(dir.Fd()), part, syscall.O_RDONLY|syscall.O_DIRECTORY|syscall.O_NOFOLLOW|syscall.O_CLOEXEC, 0)
		if errors.Is(openErr, syscall.ENOENT) && create {
			if mkErr := syscall.Mkdirat(int(dir.Fd()), part, 0700); mkErr != nil && !errors.Is(mkErr, syscall.EEXIST) {
				serr = storageErr(mkErr, "cannot create task directory %s", path)
				closeTaskFile(dir, &serr)
				return nil, serr
			}
			next, openErr = syscall.Openat(int(dir.Fd()), part, syscall.O_RDONLY|syscall.O_DIRECTORY|syscall.O_NOFOLLOW|syscall.O_CLOEXEC, 0)
		}
		if openErr != nil {
			serr = storageErr(openErr, "cannot open task directory %s", path)
			closeTaskFile(dir, &serr)
			return nil, serr
		}
		child := os.NewFile(uintptr(next), filepath.Join(dir.Name(), part))
		closeTaskFile(dir, &serr)
		if serr != nil {
			closeTaskFile(child, &serr)
			return nil, serr
		}
		dir = child
	}
	return dir, nil
}

// openTaskFile opens a regular file beneath its task directory without following symlinks.
func openTaskFile(taskDir, name string, flags int) (file *os.File, serr *StorageError) {
	if taskDir == "" || !filepath.IsLocal(name) || name == "." {
		return nil, storageErr(syscall.EINVAL, "invalid task file %q under %q", name, taskDir)
	}
	for _, part := range strings.Split(name, string(filepath.Separator)) {
		if part == ".." {
			return nil, storageErr(syscall.EINVAL, "invalid task file component in %q", name)
		}
	}
	dir, serr := openTaskDirectory(filepath.Join(taskDir, filepath.Dir(name)), flags&os.O_CREATE != 0)
	if serr != nil {
		return nil, serr
	}

	// Delay truncation until fstat has excluded devices and other nonregular files.
	fd, err := syscall.Openat(int(dir.Fd()), filepath.Base(name), flags&^os.O_TRUNC|syscall.O_NOFOLLOW|syscall.O_CLOEXEC|syscall.O_NONBLOCK, 0600)
	if err != nil {
		serr = storageErr(err, "cannot open task file %s", filepath.Join(taskDir, name))
		closeTaskFile(dir, &serr)
		return nil, serr
	}
	file = os.NewFile(uintptr(fd), filepath.Join(taskDir, name))
	opened := file
	defer func() {
		closeTaskFile(dir, &serr)
		if serr != nil {
			closeTaskFile(opened, &serr)
			file = nil
		}
	}()
	info, err := file.Stat()
	if err != nil {
		return nil, storageErr(err, "cannot inspect task file %s", file.Name())
	}
	if !info.Mode().IsRegular() {
		return nil, storageErr(syscall.EINVAL, "task file %s is not regular", file.Name())
	}
	if flags&os.O_TRUNC != 0 {
		if err := file.Truncate(0); err != nil {
			return nil, storageErr(err, "cannot truncate task file %s", file.Name())
		}
	}
	return file, nil
}

// readTaskDirectory enumerates an opened directory without following substituted ancestors.
func readTaskDirectory(path string) (entries []os.DirEntry, serr *StorageError) {
	dir, serr := openTaskDirectory(path, false)
	if serr != nil {
		return nil, serr
	}
	defer closeTaskFile(dir, &serr)
	entries, err := dir.ReadDir(-1)
	if err != nil {
		return nil, storageErr(err, "cannot list task directory %s", path)
	}
	return entries, nil
}

// readTaskFile reads a contained task file and includes failures of its close operation.
func readTaskFile(taskDir, name string) (data []byte, serr *StorageError) {
	file, serr := openTaskFile(taskDir, name, os.O_RDONLY)
	if serr != nil {
		return nil, serr
	}
	defer closeTaskFile(file, &serr)
	data, err := io.ReadAll(file)
	if err != nil {
		return nil, storageErr(err, "cannot read task file %s", file.Name())
	}
	return data, nil
}

// writeTaskFile writes a contained record, using append or truncation flags from its caller.
func writeTaskFile(path, text string, flags int) (serr *StorageError) {
	file, serr := openTaskFile(filepath.Dir(path), filepath.Base(path), flags|os.O_WRONLY|os.O_CREATE)
	if serr != nil {
		return serr
	}
	defer closeTaskFile(file, &serr)
	if _, err := io.WriteString(file, text); err != nil {
		return storageErr(err, "cannot write task file %s", path)
	}
	return nil
}
