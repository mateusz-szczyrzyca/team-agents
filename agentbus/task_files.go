package main

import (
	"os"
	"path/filepath"
)

// openTaskFile opens a file beneath its task directory without following symlinks.
func openTaskFile(taskDir, name string, flags int) (*os.File, *StorageError) {
	f, err := os.OpenFile(filepath.Join(taskDir, name), flags, 0600) //nolint:gosec // G304: RED stub; the containment tests demand descriptor-relative opens.
	if err != nil {
		return nil, storageErr(err, "cannot open task file %s", name)
	}
	return f, nil
}
