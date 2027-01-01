// Embedded in the MSI. No command lines, DLL loads, or programs from the installation.
// The 64-bit machine marker is still there before RemoveRegistryValues. Do not use
// INSTALLFOLDER from the command line or a user's Run value to identify processes.
#define UNICODE
#define _UNICODE
#include <windows.h>
#include <msi.h>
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

// Return -1 on failure, 0 when clear, 1 while waiting. Re-scan for a child
// started during shutdown. Check and terminate through the same process handle.
static int scan(const WCHAR *dir, BOOL force) {
    HANDLE snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    if (snapshot == INVALID_HANDLE_VALUE) return -1;
    PROCESSENTRY32W entry = { .dwSize = sizeof(entry) };
    int found = 0;
    for (BOOL more = Process32FirstW(snapshot, &entry); more; more = Process32NextW(snapshot, &entry)) {
        for (size_t i = 0; i < ARRAYSIZE(programs); ++i) {
            if (!same(entry.szExeFile, programs[i])) continue;
            HANDLE process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE |
                                         (force ? PROCESS_TERMINATE : 0), FALSE, entry.th32ProcessID);
            if (!process) {
                if (GetLastError() != ERROR_INVALID_PARAMETER) found = force ? -1 : 1;
                break;
            }
            WCHAR path[32768], expected[32768];
            DWORD length = ARRAYSIZE(path);
            if (!QueryFullProcessImageNameW(process, 0, path, &length) ||
                FAILED(StringCchPrintfW(expected, ARRAYSIZE(expected), L"%ls%ls", dir, programs[i]))) {
                if (WaitForSingleObject(process, 0) != WAIT_OBJECT_0) found = force ? -1 : 1;
            } else if (same(path, expected) && WaitForSingleObject(process, 0) != WAIT_OBJECT_0) {
                found = 1;
                if (force) TerminateProcess(process, 0);
            }
            CloseHandle(process);
            break;
        }
        if (found < 0) break;
    }
    if (GetLastError() != ERROR_NO_MORE_FILES) found = -1;
    CloseHandle(snapshot);
    return found;
}

// SYSTEM, only for a real uninstall. Each installed process sees the request
// independently, including a host without a window and users in other sessions.
__declspec(dllexport) UINT __stdcall CloseGlide(MSIHANDLE install) {
    (void)install;
    WCHAR dir[32768];
    if (!folder(dir, sizeof(dir))) return ERROR_INSTALL_FAILURE;
    // An interrupted uninstall must not permanently disable a working app.
    FILETIME now;
    GetSystemTimeAsFileTime(&now);
    ULARGE_INTEGER ticks = { .LowPart = now.dwLowDateTime, .HighPart = now.dwHighDateTime };
    DWORD closing = (DWORD)(ticks.QuadPart / 10000000ULL - 11644473600ULL);
    if (RegSetKeyValueW(HKEY_LOCAL_MACHINE, installer, L"Removing", REG_DWORD, &closing, sizeof(closing)))
        return ERROR_INSTALL_FAILURE;
    ULONGLONG start = GetTickCount64();
    int result;
    do {
        ULONGLONG elapsed = GetTickCount64() - start;
        result = scan(dir, elapsed >= 15000);
        if (result <= 0 || elapsed >= 18000) break;
        Sleep(200);
    } while (TRUE);
    RegDeleteKeyValueW(HKEY_LOCAL_MACHINE, installer, L"Removing");
    return result == 0 ? ERROR_SUCCESS : ERROR_INSTALL_FAILURE;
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
