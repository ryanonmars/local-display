#pragma once
// The device ACL admits interactive clients. Only the administrator-installed
// executable may issue monitor requests. Resolve its native path in the driver
// host's namespace, before impersonating the caller to inspect its process.
#include <cwchar>

namespace {
struct AccessCheck {
    wchar_t expected[1024]{};
    bool allowed = false;
};

EVT_WDF_REQUEST_IMPERSONATE InspectCaller;
void InspectCaller(WDFREQUEST request, PVOID context) {
    auto& check = *static_cast<AccessCheck*>(context);
    DWORD pid = WdfRequestGetRequestorProcessId(request);
    HANDLE process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
    if (!process) return;
    wchar_t image[1024]{};
    DWORD length = ARRAYSIZE(image);
    DWORD session = 0;
    if (ProcessIdToSessionId(pid, &session) && session != 0 &&
        QueryFullProcessImageNameW(process, PROCESS_NAME_NATIVE, image, &length) &&
        CompareStringOrdinal(image, -1, check.expected, -1, TRUE) == CSTR_EQUAL) {
        check.allowed = true;
    }
    CloseHandle(process);
}

bool Authorized(WDFREQUEST request) {
    if (WdfRequestGetRequestorMode(request) != UserMode) return false;
    wchar_t path[1024]{};
    DWORD count = GetEnvironmentVariableW(L"ProgramFiles", path, ARRAYSIZE(path));
    if (!count || count >= ARRAYSIZE(path) ||
        wcscat_s(path, L"\\Local Display\\Local Display.exe")) return false;
    HANDLE file = CreateFileW(path, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
                              nullptr, OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, nullptr);
    if (file == INVALID_HANDLE_VALUE) return false;
    AccessCheck check;
    BY_HANDLE_FILE_INFORMATION info{};
    DWORD length = GetFinalPathNameByHandleW(file, check.expected,
                                              ARRAYSIZE(check.expected), VOLUME_NAME_NT);
    bool ok = length && length < ARRAYSIZE(check.expected) &&
              GetFileInformationByHandle(file, &info) &&
              !(info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) &&
              NT_SUCCESS(WdfRequestImpersonate(request, SecurityImpersonation, InspectCaller, &check));
    CloseHandle(file);
    return ok && check.allowed;
}
}
