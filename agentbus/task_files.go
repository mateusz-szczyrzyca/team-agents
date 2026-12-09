package main

import (
	"errors"
	"io"
	"os"
	"path/filepath"
	"strings"
	"syscall"
)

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

// openTaskDirectory pins every ancestor with O_NOFOLLOW, including the task itself.
// Descriptor-relative traversal prevents a rename or a symlink swap between checks and opens.
func openTaskDirectory(path string, create bool) (dir *os.File, serr *StorageError) {
	absolute, err := filepath.Abs(path)
	if err != nil {
		return nil, storageErr(err, "cannot resolve task directory %s", path)
	}
	fd, err := syscall.Open("/", syscall.O_RDONLY|syscall.O_DIRECTORY|syscall.O_CLOEXEC, 0)
	if err != nil {
		return nil, storageErr(err, "cannot open task filesystem root")
	}
	dir = os.NewFile(uintptr(fd), "/")
	for _, part := range strings.Split(strings.TrimPrefix(absolute, "/"), "/") {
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
