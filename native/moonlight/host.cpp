// SPDX-License-Identifier: GPL-3.0-only
#include "host.hpp"

#include <windows.h>
#include <wincrypt.h>
#include <curl/curl.h>
#include <expat.h>
#include <openssl/pem.h>
#include <openssl/rand.h>
#include <openssl/ssl.h>
#include <openssl/x509.h>

#include <algorithm>
#include <array>
#include <bit>
#include <charconv>
#include <filesystem>
#include <fstream>
#include <memory>
#include <string_view>
#include <vector>

namespace {
namespace fs = std::filesystem;
constexpr size_t max_response = 1024 * 1024;
constexpr size_t max_identity = 64 * 1024;

std::string hex(const unsigned char* bytes, size_t size) {
    constexpr char digits[] = "0123456789abcdef";
    std::string result(size * 2, '\0');
    for (size_t i = 0; i < size; ++i) {
        result[i * 2] = digits[bytes[i] >> 4];
        result[i * 2 + 1] = digits[bytes[i] & 15];
    }
    return result;
}

void randomize(unsigned char* bytes, int size) {
    if (RAND_bytes(bytes, size) != 1) throw std::runtime_error("Cannot initialize stream randomness");
}

std::string random_id() {
    std::array<unsigned char, 16> bytes{};
    randomize(bytes.data(), static_cast<int>(bytes.size()));
    return hex(bytes.data(), bytes.size());
}

std::string digest(std::string_view value) {
    std::array<unsigned char, 32> bytes{};
    unsigned size = 0;
    if (EVP_Digest(value.data(), value.size(), bytes.data(), &size, EVP_sha256(), nullptr) != 1)
        throw std::runtime_error("Cannot index Sunshine identity");
    return hex(bytes.data(), size);
}

int integer(std::string_view value, int fallback = 0) {
    int n = 0;
    auto [end, error] = std::from_chars(value.data(), value.data() + value.size(), n);
    return error == std::errc{} && end == value.data() + value.size() ? n : fallback;
}

struct XmlNode {
    std::string name;
    std::string text;
    std::vector<std::unique_ptr<XmlNode>> children;
    const XmlNode* find(std::string_view key) const {
        for (const auto& child : children) if (child->name == key) return child.get();
        return nullptr;
    }
    std::string get(std::string_view key) const {
        const auto* child = find(key);
        return child ? child->text : std::string{};
    }
};

struct Xml {
    std::unique_ptr<XmlNode> root;
    std::vector<XmlNode*> stack;
    XML_Parser parser = nullptr;
    int status = 0;

    static void XMLCALL start(void* ctx, const char* name, const char** attributes) noexcept {
        auto& self = *static_cast<Xml*>(ctx);
        try {
            if (self.stack.size() >= 16) throw std::runtime_error("XML nesting limit");
            auto node = std::make_unique<XmlNode>();
            node->name = name;
            auto* next = node.get();
            if (self.stack.empty()) {
                for (auto attr = attributes; *attr; attr += 2)
                    if (std::string_view(attr[0]) == "status_code") self.status = integer(attr[1]);
                self.root = std::move(node);
            } else {
                self.stack.back()->children.push_back(std::move(node));
            }
            self.stack.push_back(next);
        } catch (...) { XML_StopParser(self.parser, XML_FALSE); }
    }
    static void XMLCALL end(void* ctx, const char*) noexcept {
        static_cast<Xml*>(ctx)->stack.pop_back();
    }
    static void XMLCALL text(void* ctx, const char* value, int length) noexcept {
        auto& self = *static_cast<Xml*>(ctx);
        try {
            if (!self.stack.empty()) self.stack.back()->text.append(value, static_cast<size_t>(length));
        } catch (...) { XML_StopParser(self.parser, XML_FALSE); }
    }
    static void XMLCALL doctype(void* ctx, const char*, const char*, const char*, int) noexcept {
        XML_StopParser(static_cast<Xml*>(ctx)->parser, XML_FALSE);
    }
    explicit Xml(const std::string& body) {
        parser = XML_ParserCreate(nullptr);
        if (!parser) throw std::runtime_error("Cannot initialize Sunshine XML parser");
        XML_SetUserData(parser, this);
        XML_SetElementHandler(parser, start, end);
        XML_SetCharacterDataHandler(parser, text);
        XML_SetStartDoctypeDeclHandler(parser, doctype);
        auto parsed = XML_Parse(parser, body.data(), static_cast<int>(body.size()), XML_TRUE);
        XML_ParserFree(parser);
        if (parsed != XML_STATUS_OK || !root || root->name != "root")
            throw std::runtime_error("Sunshine returned invalid XML");
        if (status == 401) throw AuthenticationError("Sunshine rejected the paired client certificate");
        if (status != 200) throw std::runtime_error("Sunshine rejected the request (status " + std::to_string(status) + ")");
    }
};

struct Identity {
    std::string cert;
    std::string key;
    std::string pin;
    ~Identity() { OPENSSL_cleanse(key.data(), key.size()); }
    std::string unique_id() const { return digest(cert).substr(0, 16); }
};

fs::path identity_path(const Arguments& args) {
    wchar_t* raw = nullptr;
    size_t size = 0;
    const auto result = _wdupenv_s(&raw, &size, L"LOCALAPPDATA");
    const std::unique_ptr<wchar_t, decltype(&free)> appdata(raw, free);
    if (result != 0 || !raw || size <= 1) throw std::runtime_error("LOCALAPPDATA is unavailable");
    const auto host_port = args.host + ":" + std::to_string(args.port);
    return fs::path(appdata.get()) / L"macbridge" / L"moonlight" / (digest(host_port) + ".dpapi");
}

Identity load_identity(const fs::path& path) {
    if (!fs::exists(path)) return {};
    if (fs::file_size(path) > max_identity) throw AuthenticationError("Stored Sunshine pairing data is invalid");
    std::ifstream file(path, std::ios::binary);
    std::string encrypted((std::istreambuf_iterator<char>(file)), {});
    DATA_BLOB input{static_cast<DWORD>(encrypted.size()), reinterpret_cast<BYTE*>(encrypted.data())};
    DATA_BLOB output{};
    if (!CryptUnprotectData(&input, nullptr, nullptr, nullptr, nullptr, CRYPTPROTECT_UI_FORBIDDEN, &output))
        throw AuthenticationError("Cannot decrypt Sunshine pairing data for this Windows user");
    // The LocalFree deleter owns the DPAPI buffer even if string allocation fails.
    auto release = [size = output.cbData](BYTE* data) { SecureZeroMemory(data, size); LocalFree(data); };
    std::unique_ptr<BYTE, decltype(release)> owned(output.pbData, release);
    const std::string_view clear(reinterpret_cast<const char*>(output.pbData), output.cbData);
    const size_t one = clear.find('\0');
    const size_t two = one == std::string_view::npos ? one : clear.find('\0', one + 1);
    if (one == std::string_view::npos || two == std::string_view::npos || two + 1 == clear.size())
        throw AuthenticationError("Stored Sunshine pairing data is invalid");
    return {std::string(clear.substr(0, one)), std::string(clear.substr(one + 1, two - one - 1)),
            std::string(clear.substr(two + 1))};
}

void save_identity(const fs::path& path, const Identity& identity) {
    fs::create_directories(path.parent_path());
    std::string clear = identity.cert + '\0' + identity.key + '\0' + identity.pin;
    DATA_BLOB input{static_cast<DWORD>(clear.size()), reinterpret_cast<BYTE*>(clear.data())};
    DATA_BLOB output{};
    const bool encrypted = CryptProtectData(&input, L"MacBridge Sunshine pairing", nullptr, nullptr,
                                            nullptr, CRYPTPROTECT_UI_FORBIDDEN, &output);
    OPENSSL_cleanse(clear.data(), clear.size());
    if (!encrypted) throw AuthenticationError("Cannot protect Sunshine pairing data");
    const std::unique_ptr<void, decltype(&LocalFree)> owned(output.pbData, LocalFree);
    fs::path temporary = path;
    temporary += L"." + std::to_wstring(GetCurrentProcessId()) + L".tmp";
    {
        std::ofstream file(temporary, std::ios::binary | std::ios::trunc);
        file.write(reinterpret_cast<const char*>(output.pbData), output.cbData);
        file.close();
        if (!file) {
            std::error_code ignored;
            fs::remove(temporary, ignored);
            throw AuthenticationError("Cannot write Sunshine pairing data");
        }
    }
    if (!MoveFileExW(temporary.c_str(), path.c_str(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)) {
        std::error_code ignored;
        fs::remove(temporary, ignored);
        throw AuthenticationError("Cannot save Sunshine pairing data");
    }
}

size_t receive(char* data, size_t size, size_t count, void* context) noexcept {
    auto& body = *static_cast<std::string*>(context);
    if (count && size > (max_response - body.size()) / count) return 0;
    try { body.append(data, size * count); } catch (...) { return 0; }
    return size * count;
}

int cancelled(void* context, curl_off_t, curl_off_t, curl_off_t, curl_off_t) noexcept {
    return static_cast<const std::atomic_bool*>(context)->load() ? 1 : 0;
}

int verify_pin(X509_STORE_CTX* store, void* context) noexcept {
    X509* peer = X509_STORE_CTX_get0_cert(store);
    auto* expected = static_cast<X509*>(context);
    if (peer && expected && X509_cmp(peer, expected) == 0 &&
        X509_cmp_current_time(X509_get0_notBefore(peer)) < 0 &&
        X509_cmp_current_time(X509_get0_notAfter(peer)) > 0) {
        X509_STORE_CTX_set_error(store, X509_V_OK);
        return 1;
    }
    X509_STORE_CTX_set_error(store, X509_V_ERR_APPLICATION_VERIFICATION);
    return 0;
}

CURLcode pin_tls(CURL*, void* context, void* cert) noexcept {
    SSL_CTX_set_cert_verify_callback(static_cast<SSL_CTX*>(context), verify_pin, cert);
    return CURLE_OK;
}

class Http {
    std::string host_;
    const std::atomic_bool& stop_;
public:
    int http_port;
    int https_port;
    Http(const Arguments& args, const std::atomic_bool& stop)
        : host_(args.host.find(':') == std::string::npos ? args.host : "[" + args.host + "]"),
          stop_(stop), http_port(args.port), https_port(args.port - 5) {}

    std::string request(std::string_view path, std::string_view query, const Identity* identity,
                        const char* pin, long timeout, const HTTP_REQUEST_DATA* data = nullptr) const {
        const bool encrypted = identity != nullptr;
        const auto url = (encrypted ? "https://" : "http://") + host_ + ":" +
            std::to_string(encrypted ? https_port : http_port) + std::string(path) +
            (query.empty() ? "" : "?" + std::string(query));
        std::unique_ptr<CURL, decltype(&curl_easy_cleanup)> curl(curl_easy_init(), curl_easy_cleanup);
        if (!curl) throw std::runtime_error("Cannot initialize Sunshine HTTP");
        auto* handle = curl.get();
        auto set = [&](CURLoption option, auto value) {
            if (curl_easy_setopt(handle, option, value) != CURLE_OK)
                throw std::runtime_error("Cannot configure the Sunshine HTTP transport");
        };
        std::string body;
        set(CURLOPT_URL, url.c_str());
        set(CURLOPT_PROXY, "");
        set(CURLOPT_HTTP_VERSION, static_cast<long>(CURL_HTTP_VERSION_1_1));
        set(CURLOPT_FOLLOWLOCATION, 0L);
        set(CURLOPT_FORBID_REUSE, 1L);
        set(CURLOPT_FRESH_CONNECT, 1L);
        set(CURLOPT_CONNECTTIMEOUT_MS, 3000L);
        set(CURLOPT_TIMEOUT_MS, timeout);
        set(CURLOPT_WRITEFUNCTION, receive);
        set(CURLOPT_WRITEDATA, &body);
        set(CURLOPT_NOPROGRESS, 0L);
        set(CURLOPT_XFERINFOFUNCTION, cancelled);
        // Allow the upstream pairing state machine to send its cleanup request.
        const std::atomic_bool cleanup_stop{false};
        set(CURLOPT_XFERINFODATA, path == "/unpair" ? &cleanup_stop : &stop_);
        std::unique_ptr<X509, decltype(&X509_free)> expected(nullptr, X509_free);
        if (encrypted) {
            if (!pin || !*pin) throw AuthenticationError("Only PIN-authenticated self-signed Sunshine hosts are supported");
            const char* backend = curl_version_info(CURLVERSION_NOW)->ssl_version;
            if (!backend || !std::string_view(backend).starts_with("OpenSSL/"))
                throw AuthenticationError("The native helper requires an OpenSSL-backed libcurl for certificate pinning");
            std::unique_ptr<BIO, decltype(&BIO_free)> bio(BIO_new_mem_buf(pin, -1), BIO_free);
            if (!bio) throw AuthenticationError("Cannot read the Sunshine certificate pin");
            expected.reset(PEM_read_bio_X509(bio.get(), nullptr, nullptr, nullptr));
            if (!expected) throw AuthenticationError("The Sunshine certificate pin is invalid");
            curl_blob cert{const_cast<char*>(identity->cert.data()), identity->cert.size(), CURL_BLOB_NOCOPY};
            curl_blob key{const_cast<char*>(identity->key.data()), identity->key.size(), CURL_BLOB_NOCOPY};
            set(CURLOPT_SSLCERT_BLOB, &cert);
            set(CURLOPT_SSLKEY_BLOB, &key);
            set(CURLOPT_SSLCERTTYPE, "PEM");
            set(CURLOPT_SSLKEYTYPE, "PEM");
            set(CURLOPT_SSL_VERIFYPEER, 1L);
            // Self-signed Sunshine certificates have no address SAN. The exact leaf
            // authenticated during pairing is required by the TLS verify callback.
            set(CURLOPT_SSL_VERIFYHOST, 0L);
            set(CURLOPT_SSL_CTX_FUNCTION, pin_tls);
            set(CURLOPT_SSL_CTX_DATA, expected.get());
        }
        std::unique_ptr<curl_slist, decltype(&curl_slist_free_all)> headers(nullptr, curl_slist_free_all);
        if (data && data->postBody) {
            set(CURLOPT_POST, 1L);
            set(CURLOPT_POSTFIELDS, reinterpret_cast<const char*>(data->postBody));
            set(CURLOPT_POSTFIELDSIZE_LARGE, static_cast<curl_off_t>(data->postBodyLength));
            if (data->contentType) {
                const auto type = std::string("Content-Type: ") + data->contentType;
                headers.reset(curl_slist_append(nullptr, type.c_str()));
                if (!headers) throw std::runtime_error("Cannot allocate Sunshine HTTP headers");
                set(CURLOPT_HTTPHEADER, headers.get());
            }
        }
        auto result = curl_easy_perform(handle);
        if (result == CURLE_PEER_FAILED_VERIFICATION)
            throw AuthenticationError("Sunshine certificate changed or expired; verify the host before pairing again");
        if (result != CURLE_OK)
            throw std::runtime_error(std::string("Sunshine transport failed: ") + curl_easy_strerror(result));
        long status = 0;
        curl_easy_getinfo(handle, CURLINFO_RESPONSE_CODE, &status);
        if (!data && status == 401) throw AuthenticationError("Sunshine rejected the paired client certificate");
        // Pairing parses XML even on unsuccessful HTTP status codes.
        if (!data && status != 200) throw std::runtime_error("Unexpected Sunshine HTTP status " + std::to_string(status));
        return body;
    }
};

Identity pair_host(const Http& http, const std::string& version,
                   const std::function<void(const std::string&)>& show_pin) {
    CLIENT_KEYPAIR_CONFIG key_config{"RSA", "2048", "MacBridge Moonlight", 0};
    std::unique_ptr<CLIENT_KEYPAIR, decltype(&LiFreeClientKeyPair)> key(
        LiGenerateClientKeyPair(&key_config), LiFreeClientKeyPair);
    std::unique_ptr<char, decltype(&LiFreePairingPin)> pin(LiGeneratePairingPin(), LiFreePairingPin);
    if (!key || !pin) throw AuthenticationError("Could not generate a Sunshine pairing identity");
    Identity identity{key->clientCertPem, key->clientKeyPem, {}};
    const auto unique_id = identity.unique_id();
    PAIRING_CONFIG config{};
    config.pin = pin.get();
    config.clientCertPem = key->clientCertPem;
    config.clientKeyPem = key->clientKeyPem;
    config.uniqueId = unique_id.c_str();
    config.clientDeviceName = "MacBridge";
    config.appVersion = version.c_str();
    std::unique_ptr<PAIRING_CONTEXT, decltype(&LiFreePairingContext)> state(
        LiAllocatePairingContext(&config), LiFreePairingContext);
    if (!state) throw AuthenticationError("Could not initialize Sunshine pairing");
    show_pin(pin.get());
    std::string previous;
    std::exception_ptr transport_failure;
    for (int step = 0; step < 12; ++step) {
        PHTTP_REQUEST_DATA raw = nullptr;
        const int status = LiNextPairingStep(state.get(), &raw,
            previous.empty() ? nullptr : reinterpret_cast<const uint8_t*>(previous.data()), previous.size());
        std::unique_ptr<HTTP_REQUEST_DATA, decltype(&LiFreeHttpRequestData)> request(raw, LiFreeHttpRequestData);
        if (status == LI_PS_OK && !identity.pin.empty()) return identity;
        if (status != LI_PS_SEND_REQ || !request) {
            if (transport_failure) std::rethrow_exception(transport_failure);
            if (status == LI_PS_INCORRECT_PIN) throw AuthenticationError("Sunshine rejected the pairing PIN");
            throw AuthenticationError("Sunshine pairing did not complete (stage result " + std::to_string(status) + ")");
        }
        try {
            previous = http.request(request->path, request->query ? request->query : "",
                request->useHttps ? &identity : nullptr, request->unverifiedCertPem,
                request->timeoutMs ? static_cast<long>(request->timeoutMs) : 120000L, request.get());
            if (request->useHttps && request->unverifiedCertPem) identity.pin = request->unverifiedCertPem;
        } catch (...) {
            if (!transport_failure) transport_failure = std::current_exception();
            previous.clear();
        }
    }
    throw AuthenticationError("Sunshine pairing exceeded the expected number of phases");
}
} // namespace

SERVER_INFORMATION NegotiatedStream::server_info() const {
    SERVER_INFORMATION result{};
    result.address = address.c_str();
    result.serverInfoAppVersion = version.c_str();
    result.serverInfoGfeVersion = gfe_version.empty() ? nullptr : gfe_version.c_str();
    result.rtspSessionUrl = rtsp_url.c_str();
    result.serverCodecModeSupport = codec_modes;
    return result;
}

NegotiatedStream negotiate(const Arguments& args, const std::atomic_bool& stop,
                           const std::function<void(const std::string&)>& show_pin) {
    const auto path = identity_path(args);
    auto identity = load_identity(path);
    if (identity.pin.empty() && !args.pair)
        throw std::runtime_error("Sunshine is not paired; select Sunshine / Moonlight to pair");
    Http http(args, stop);
    const Xml discovery(http.request("/serverinfo", "uniqueid=0123456789ABCDEF&uuid=" + random_id(),
                                    nullptr, nullptr, 4000));
    const int https = integer(discovery.root->get("HttpsPort"), http.https_port);
    if (https < 1 || https > 65535) throw std::runtime_error("Sunshine returned an invalid HTTPS port");
    http.https_port = https;
    if (identity.pin.empty()) {
        auto fresh = pair_host(http, discovery.root->get("appversion"), show_pin);
        save_identity(path, fresh);
        identity = fresh;
    }
    const auto query = "uniqueid=" + identity.unique_id();
    auto request = [&](std::string_view path, const std::string& arguments = "") {
        return Xml(http.request(path, query + "&uuid=" + random_id() + arguments,
                                &identity, identity.pin.c_str(), 5000));
    };
    const auto info = request("/serverinfo");
    if (info.root->get("PairStatus") != "1") throw AuthenticationError("Sunshine has revoked this client's pairing");
    NegotiatedStream stream;
    stream.address = args.host;
    stream.version = info.root->get("appversion");
    stream.gfe_version = info.root->get("GfeVersion");
    stream.codec_modes = integer(info.root->get("ServerCodecModeSupport"), SCM_H264);
    if (stream.version.empty()) throw std::runtime_error("Sunshine omitted its protocol version");
    if (args.hevc && !(stream.codec_modes & SCM_HEVC))
        throw std::runtime_error("Sunshine did not advertise HEVC Main; try H.264");

    const auto apps = request("/applist");
    int desktop = 0;
    for (const auto& app : apps.root->children) {
        if (app->name == "App" && app->get("AppTitle") == "Desktop") desktop = integer(app->get("ID"));
    }
    if (desktop <= 0) throw std::runtime_error("Sunshine has no application named Desktop");
    const int active = integer(info.root->get("currentgame"));
    if (active && active != desktop)
        throw std::runtime_error("Sunshine is running another app; end that session before connecting to Desktop");

    auto& config = stream.configuration;
    LiInitializeStreamConfiguration(&config);
    config.width = args.width;
    config.height = args.height;
    config.fps = args.fps;
    config.bitrate = args.bitrate;
    config.packetSize = 1024;
    config.streamingRemotely = STREAM_CFG_AUTO;
    config.audioConfiguration = AUDIO_CONFIGURATION_STEREO;
    config.supportedVideoFormats = args.hevc ? VIDEO_FORMAT_H265 : VIDEO_FORMAT_H264;
    config.colorSpace = COLORSPACE_REC_709;
    config.colorRange = COLOR_RANGE_LIMITED;
    config.encryptionFlags = ENCFLG_ALL;
    randomize(reinterpret_cast<unsigned char*>(config.remoteInputAesKey), sizeof(config.remoteInputAesKey));
    randomize(reinterpret_cast<unsigned char*>(config.remoteInputAesIv), 4);
    uint32_t key_id = 0;
    for (size_t i = 0; i < 4; ++i) key_id = (key_id << 8) | static_cast<unsigned char>(config.remoteInputAesIv[i]);
    // Launch parameters follow Moonlight Qt NvHTTP::startApp().
    const auto arguments = "&appid=" + std::to_string(desktop) + "&mode=" + std::to_string(args.width) +
        "x" + std::to_string(args.height) + "x" + std::to_string(args.fps) +
        "&additionalStates=1&sops=1&rikey=" +
        hex(reinterpret_cast<const unsigned char*>(config.remoteInputAesKey), sizeof(config.remoteInputAesKey)) +
        "&rikeyid=" + std::to_string(std::bit_cast<int32_t>(key_id)) +
        "&localAudioPlayMode=1&surroundAudioInfo=" +
        std::to_string(SURROUNDAUDIOINFO_FROM_AUDIO_CONFIGURATION(config.audioConfiguration)) +
        "&remoteControllersBitmap=0&gcmap=0&gcpersist=0" + LiGetLaunchUrlQueryParameters();
    auto launch = request(active == desktop ? "/resume" : "/launch", arguments);
    stream.rtsp_url = launch.root->get("sessionUrl0");
    if (!stream.rtsp_url.starts_with("rtsp://") && !stream.rtsp_url.starts_with("rtspenc://"))
        throw std::runtime_error("Sunshine did not return a valid RTSP session URL");
    return stream;
}
