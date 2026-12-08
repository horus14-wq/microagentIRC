//go:build !windows

package main

import (
	"os"
	"os/exec"
	"path/filepath"
	"syscall"
	"unsafe"
)

// shutdownSignals are the signals a daemon or the stdio shim stops cleanly on: SIGINT from a terminal and SIGTERM
// from a service manager.
func shutdownSignals() []os.Signal { return []os.Signal{os.Interrupt, syscall.SIGTERM} }

// detach puts the started daemon in its own session, so it survives the shell that started it and owns no terminal.
func detach(cmd *exec.Cmd) {
	cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
}

// startDetached starts the daemon command; there is no job-object equivalent to fall back from.
func startDetached(newCmd func() *exec.Cmd) (*exec.Cmd, error) {
	cmd := newCmd()
	return cmd, cmd.Start()
}

// stableBinaryPath is where `mairc install` copies a binary that sits in a temporary or Downloads
// directory: the user's bin directory, on PATH for the usual shells.
func stableBinaryPath(home string) string {
	return filepath.Join(home, ".local", "bin", "mairc")
}

// termSize asks the terminal on f for its size in characters (ioctl TIOCGWINSZ); false when f is not a terminal.
// A terminal that does not know its size (a pseudo-terminal nobody sized) answers 0 x 0.
func termSize(f *os.File) (cols, rows int, ok bool) {
	var ws struct{ rows, cols, xPixels, yPixels uint16 }
	_, _, errno := syscall.Syscall(syscall.SYS_IOCTL, f.Fd(), uintptr(syscall.TIOCGWINSZ),
		uintptr(unsafe.Pointer(&ws))) // #nosec G103 -- the ioctl writes the window size into ws
	if errno != 0 {
		return 0, 0, false
	}
	return int(ws.cols), int(ws.rows), true
}

// enableVT does nothing: Unix terminals take ANSI escape codes as they are.
func enableVT(*os.File) {}
