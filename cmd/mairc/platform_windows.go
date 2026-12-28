//go:build windows

package main

import (
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"syscall"
	"unsafe"
)

// openReviewKey rejects reparse points and nonregular files; Windows ACLs are managed by the user.
func openReviewKey(path string) (*os.File, error) {
	before, err := os.Lstat(path)
	if err != nil || !before.Mode().IsRegular() {
		return nil, errors.New("invalid review key file")
	}
	f, err := os.Open(path)
	if err != nil {
		return nil, errors.New("invalid review key file")
	}
	info, err := f.Stat()
	if err != nil || !info.Mode().IsRegular() || !os.SameFile(before, info) {
		_ = f.Close()
		return nil, errors.New("invalid review key file")
	}
	return f, nil
}

// Windows process-creation flags (Win32 "Process Creation Flags"). The syscall package exports only some of them.
const (
	detachedProcess       = 0x00000008 // the child gets no console, so the parent's console closing sends it nothing
	createNewProcessGroup = 0x00000200 // a Ctrl+C aimed at the parent's group does not reach the child
	breakawayFromJob      = 0x01000000 // CREATE_BREAKAWAY_FROM_JOB: leave a kill-on-close job the agent CLI runs under
)

// shutdownSignals are the signals a daemon or the stdio shim stops cleanly on. Windows delivers no SIGTERM to a console
// application; os.Interrupt is Ctrl+C, which is also what a service manager's stop reaches through the console control
// handler.
func shutdownSignals() []os.Signal { return []os.Signal{os.Interrupt} }

// detach starts the daemon without a console of its own and in its own process group, so closing the console that
// started it does not stop it; HideWindow keeps the console window off the desktop. CREATE_BREAKAWAY_FROM_JOB lets
// the daemon leave a job object the agent CLI runs under — agent harnesses and terminals increasingly place their
// children in kill-on-close jobs, which DETACHED_PROCESS alone does not escape (mairc-vq8).
func detach(cmd *exec.Cmd) {
	cmd.SysProcAttr = &syscall.SysProcAttr{
		CreationFlags: detachedProcess | createNewProcessGroup | breakawayFromJob,
		HideWindow:    true,
	}
}

// startDetached starts a fresh daemon command and returns it started. When the job does not allow breaking away,
// CreateProcess fails and the daemon is retried inside the job: one that dies with its CLI is the bug this
// prevents, and a job that forbids breakaway is no worse off than before the flag existed.
func startDetached(newCmd func() *exec.Cmd) (*exec.Cmd, error) {
	cmd := newCmd()
	if err := cmd.Start(); err == nil {
		return cmd, nil
	}
	cmd = newCmd()
	cmd.SysProcAttr.CreationFlags &^= breakawayFromJob
	return cmd, cmd.Start()
}

// stableBinaryPath is where `mairc install` copies a binary that sits in a temporary or Downloads
// directory: a bin directory under the user's profile.
func stableBinaryPath(home string) string {
	return filepath.Join(home, "bin", "mairc.exe")
}

// consoleScreenBufferInfo is the Win32 CONSOLE_SCREEN_BUFFER_INFO: COORD and SMALL_RECT are pairs and quads of
// int16, so the layout has no padding.
type consoleScreenBufferInfo struct {
	sizeX, sizeY             int16
	cursorX, cursorY         int16
	attributes               uint16
	left, top, right, bottom int16
	maxX, maxY               int16
}

// termSize asks the console on f for the size of its window in characters (GetConsoleScreenBufferInfo); false when
// f is not a console.
func termSize(f *os.File) (cols, rows int, ok bool) {
	var info consoleScreenBufferInfo
	get := syscall.NewLazyDLL("kernel32.dll").NewProc("GetConsoleScreenBufferInfo")
	r, _, _ := get.Call(f.Fd(), uintptr(unsafe.Pointer(&info))) // #nosec G103 -- the call writes the info into info
	if r == 0 || info.right < info.left || info.bottom < info.top {
		return 0, 0, false
	}
	return int(info.right-info.left) + 1, int(info.bottom-info.top) + 1, true
}

// enableVirtualTerminalProcessing is the console mode flag that makes a Windows console obey ANSI escape codes.
const enableVirtualTerminalProcessing = 0x0004

// enableVT turns on ANSI escape codes in the console on f, which Windows 10 and later consoles accept but do not all
// have on; Go does not turn it on. A console that refuses keeps its mode, and the screen then shows escape codes.
func enableVT(f *os.File) {
	h := syscall.Handle(f.Fd())
	var mode uint32
	if syscall.GetConsoleMode(h, &mode) != nil || mode&enableVirtualTerminalProcessing != 0 {
		return
	}
	set := syscall.NewLazyDLL("kernel32.dll").NewProc("SetConsoleMode")
	_, _, _ = set.Call(uintptr(h), uintptr(mode|enableVirtualTerminalProcessing))
}
