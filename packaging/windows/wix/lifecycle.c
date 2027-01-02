// Embedded in the MSI. No command lines, DLL loads, or programs from the installation.
// The 64-bit machine marker is still there before RemoveRegistryValues. Do not use
// INSTALLFOLDER from the command line or a user's Run value to identify processes.
#define UNICODE
#define _UNICODE
#include <windows.h>
#include <msi.h>
#include <msiquery.h>
#include <tlhelp32.h>
#include <strsafe.h>

static const WCHAR installer[] = L"SOFTWARE\\Glide\\Installer";
static const WCHAR run[] = L"Software\\Microsoft\\Windows\\CurrentVersion\\Run";
static const WCHAR *const programs[] = { L"Glide.exe", L"glide-client.exe", L"glide-host.exe" };

static BOOL folder(WCHAR *path, DWORD bytes) {
    if (RegGetValueW(HKEY_LOCAL_MACHINE, installer, L"InstallDir", RRF_RT_REG_SZ, NULL, path, &bytes))
        return FALSE;
    // MSI directory properties end in a backslash.
    size_t n = wcslen(path);
    return n > 3 && path[1] == L':' && path[2] == L'\\' && path[n - 1] == L'\\';
}

static BOOL same(const WCHAR *a, const WCHAR *b) {
    return CompareStringOrdinal(a, -1, b, -1, TRUE) == CSTR_EQUAL;
}

static void note(MSIHANDLE install, const WCHAR *message, DWORD pid) {
    MSIHANDLE record = MsiCreateRecord(1);
    if (!record) return;
    MsiRecordSetStringW(record, 0, message);
    MsiRecordSetInteger(record, 1, (int)pid);
    MsiProcessMessage(install, INSTALLMESSAGE_INFO, record);
    MsiCloseHandle(record);
}

// Only on access denied. Use the uninstall thread's own temporary token,
// never change the privileges of the installer process or another user.
static HANDLE open_candidate(DWORD pid, DWORD access) {
    HANDLE process = OpenProcess(access, FALSE, pid);
    if (process || GetLastError() != ERROR_ACCESS_DENIED) return process;
    HANDLE token;
    if (OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, TRUE, &token)) {
        CloseHandle(token);
        return NULL; // already impersonating
    }
    if (GetLastError() != ERROR_NO_TOKEN || !ImpersonateSelf(SecurityImpersonation)) return NULL;
    if (OpenThreadToken(GetCurrentThread(), TOKEN_ADJUST_PRIVILEGES, TRUE, &token)) {
        TOKEN_PRIVILEGES t = { .PrivilegeCount = 1 };
        t.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
        if (LookupPrivilegeValueW(NULL, SE_DEBUG_NAME, &t.Privileges[0].Luid) &&
            AdjustTokenPrivileges(token, FALSE, &t, 0, NULL, NULL) && GetLastError() == ERROR_SUCCESS)
            process = OpenProcess(access, FALSE, pid);
        CloseHandle(token);
    }
    RevertToSelf();
    return process;
}

// A name alone can neither authorize a termination nor block removal. Re-scan
// for a child started during shutdown. Check and terminate on the same handle.
static BOOL scan(MSIHANDLE install, const WCHAR *dir, BOOL force) {
    HANDLE snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    if (snapshot == INVALID_HANDLE_VALUE) {
        note(install, L"Glide: cannot list processes. Continuing uninstall.", 0);
        return FALSE;
    }
    PROCESSENTRY32W entry = { .dwSize = sizeof(entry) };
    BOOL found = FALSE;
    for (BOOL more = Process32FirstW(snapshot, &entry); more; more = Process32NextW(snapshot, &entry)) {
        for (size_t i = 0; i < ARRAYSIZE(programs); ++i) {
            if (!same(entry.szExeFile, programs[i])) continue;
            DWORD pid = entry.th32ProcessID;
            DWORD query = PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE;
            HANDLE process = open_candidate(pid, query | (force ? PROCESS_TERMINATE : 0));
            BOOL can_end = force && process;
            if (!process && force) process = open_candidate(pid, query);
            if (!process) {
                note(install, L"Glide: cannot open process [1]. Skipping it.", pid);
                break;
            }
            WCHAR path[32768], expected[32768];
            DWORD length = ARRAYSIZE(path);
            if (!QueryFullProcessImageNameW(process, 0, path, &length) ||
                FAILED(StringCchPrintfW(expected, ARRAYSIZE(expected), L"%ls%ls", dir, programs[i]))) {
                note(install, L"Glide: cannot verify image path for process [1]. Skipping it.", pid);
            } else if (same(path, expected) && WaitForSingleObject(process, 0) == WAIT_TIMEOUT) {
                found = TRUE;
                if (can_end) {
                    note(install, L"Glide: ending installed process [1] after the grace period.", pid);
                    TerminateProcess(process, 0);
                }
            }
            CloseHandle(process);
            break;
        }
    }
    if (GetLastError() != ERROR_NO_MORE_FILES)
        note(install, L"Glide: could not finish listing processes.", 0);
    CloseHandle(snapshot);
    return found;
}

// SYSTEM, only for a real uninstall. Each installed process sees the request
// independently, including a host without a window and users in other sessions.
__declspec(dllexport) UINT __stdcall CloseGlide(MSIHANDLE install) {
    WCHAR dir[32768];
    if (!folder(dir, sizeof(dir))) {
        note(install, L"Glide: missing or invalid InstallDir. Skipping process cleanup.", 0);
        return ERROR_SUCCESS;
    }
    // An interrupted uninstall must not permanently disable a working app.
    FILETIME now;
    GetSystemTimeAsFileTime(&now);
    ULARGE_INTEGER ticks = { .LowPart = now.dwLowDateTime, .HighPart = now.dwHighDateTime };
    DWORD closing = (DWORD)(ticks.QuadPart / 10000000ULL - 11644473600ULL);
    if (RegSetKeyValueW(HKEY_LOCAL_MACHINE, installer, L"Removing", REG_DWORD, &closing, sizeof(closing)))
        note(install, L"Glide: could not publish shutdown request.", 0);
    ULONGLONG start = GetTickCount64();
    BOOL found;
    do {
        ULONGLONG elapsed = GetTickCount64() - start;
        found = scan(install, dir, elapsed >= 15000);
        if (!found || elapsed >= 18000) break;
        Sleep(200);
    } while (TRUE);
    RegDeleteKeyValueW(HKEY_LOCAL_MACHINE, installer, L"Removing");
    if (found) note(install, L"Glide: an installed process is still running. Stopping uninstall.", 0);
    return found ? ERROR_INSTALL_FAILURE : ERROR_SUCCESS;
}

// Impersonated. Only compare text. Never expand variables, open a target or
// enumerate other users' hives. A SYSTEM deployment may have no user hive.
__declspec(dllexport) UINT __stdcall RemoveGlideRun(MSIHANDLE install) {
    (void)install;
    WCHAR exe[32768], value[32768];
    HKEY user;
    if (!folder(exe, sizeof(exe)) || FAILED(StringCchCatW(exe, ARRAYSIZE(exe), programs[0])) ||
        RegOpenCurrentUser(KEY_QUERY_VALUE | KEY_SET_VALUE, &user)) return ERROR_SUCCESS;
    DWORD bytes = sizeof(value);
    if (!RegGetValueW(user, run, L"Glide", RRF_RT_REG_SZ, NULL, value, &bytes)) {
        WCHAR *p = value;
        if (*p == L'"') {
            WCHAR *end = wcschr(++p, L'"');
            if (end && (!end[1] || end[1] == L' ' || end[1] == L'\t')) *end = 0;
            else p = value;
        }
        if (same(p, exe)) RegDeleteKeyValueW(user, run, L"Glide");
    }
    RegCloseKey(user);
    return ERROR_SUCCESS;
}

// Windows Installer writes Ready=0 with the new product code and restores
// both values on rollback. Only publish the replacement on commit.
__declspec(dllexport) UINT __stdcall GlideReady(MSIHANDLE install) {
    (void)install;
    DWORD ready = 1;
    return RegSetKeyValueW(HKEY_LOCAL_MACHINE, installer, L"Ready", REG_DWORD, &ready, sizeof(ready))
        ? ERROR_INSTALL_FAILURE : ERROR_SUCCESS;
}
