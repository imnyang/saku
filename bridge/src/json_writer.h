#ifndef SAKU_JSON_WRITER_H
#define SAKU_JSON_WRITER_H

#include <cassert>
#include <cmath>
#include <cstddef>
#include <locale>
#include <sstream>
#include <string>
#include <string_view>
#include <type_traits>
#include <utility>
#include <vector>

namespace saku_json {

// Mirrors the bridge's original escaping: quotes, backslashes and control
// characters are escaped; UTF-8 bytes pass through unchanged.
inline void append_string(std::string& out, std::string_view value) {
    static constexpr char hex[] = "0123456789abcdef";
    out.push_back('"');
    for (const char ch : value) {
        const unsigned char c = static_cast<unsigned char>(ch);
        switch (c) {
        case '"':
            out.append("\\\"");
            break;
        case '\\':
            out.append("\\\\");
            break;
        case '\b':
            out.append("\\b");
            break;
        case '\f':
            out.append("\\f");
            break;
        case '\n':
            out.append("\\n");
            break;
        case '\r':
            out.append("\\r");
            break;
        case '\t':
            out.append("\\t");
            break;
        default:
            if (c < 0x20) {
                out.append("\\u00");
                out.push_back(hex[(c >> 4) & 0x0f]);
                out.push_back(hex[c & 0x0f]);
            } else {
                out.push_back(static_cast<char>(c));
            }
        }
    }
    out.push_back('"');
}

// Minimal compact JSON writer. It tracks container state so callers only write
// keys and values in order; commas and nesting are handled here. Pre-serialized
// fragments can be embedded with raw().
class Writer {
public:
    explicit Writer(std::size_t reserve = 64) { out_.reserve(reserve); }

    Writer(const Writer&) = delete;
    Writer& operator=(const Writer&) = delete;

    Writer& begin_object() {
        before_value();
        stack_.push_back(Frame{Kind::Object, false, false});
        out_.push_back('{');
        return *this;
    }

    Writer& end_object() {
        close(Kind::Object, '}');
        return *this;
    }

    Writer& begin_array() {
        before_value();
        stack_.push_back(Frame{Kind::Array, false, false});
        out_.push_back('[');
        return *this;
    }

    Writer& end_array() {
        close(Kind::Array, ']');
        return *this;
    }

    Writer& key(std::string_view name) {
        assert(!stack_.empty() && stack_.back().kind == Kind::Object);
        assert(!stack_.back().expecting_value);
        Frame& frame = stack_.back();
        if (frame.has_items) {
            out_.push_back(',');
        }
        frame.has_items = true;
        frame.expecting_value = true;
        append_string(out_, name);
        out_.push_back(':');
        return *this;
    }

    Writer& string(std::string_view value) {
        before_value();
        append_string(out_, value);
        return *this;
    }

    Writer& raw(std::string_view fragment) {
        before_value();
        out_.append(fragment.data(), fragment.size());
        return *this;
    }

    Writer& boolean(bool value) {
        before_value();
        out_.append(value ? "true" : "false");
        return *this;
    }

    Writer& null() {
        before_value();
        out_.append("null");
        return *this;
    }

    template <typename T>
    Writer& number(T value) {
        static_assert(std::is_arithmetic<T>::value && !std::is_same<T, bool>::value,
                      "number() expects a non-bool arithmetic value");
        before_value();
        if constexpr (std::is_floating_point<T>::value) {
            if (!std::isfinite(value)) {
                out_.append("null");
            } else {
                std::ostringstream formatted;
                formatted.imbue(std::locale::classic());
                formatted << value;
                out_.append(formatted.str());
            }
        } else {
            out_.append(std::to_string(value));
        }
        return *this;
    }

    Writer& string_field(std::string_view name, std::string_view value) {
        key(name);
        return string(value);
    }

    Writer& raw_field(std::string_view name, std::string_view value) {
        key(name);
        return raw(value);
    }

    Writer& boolean_field(std::string_view name, bool value) {
        key(name);
        return boolean(value);
    }

    Writer& null_field(std::string_view name) {
        key(name);
        return null();
    }

    template <typename T>
    Writer& number_field(std::string_view name, T value) {
        key(name);
        return number(value);
    }

    const std::string& str() const { return out_; }
    std::string take() { return std::move(out_); }

private:
    enum class Kind { Object, Array };

    struct Frame {
        Kind kind;
        bool has_items;
        bool expecting_value;
    };

    void before_value() {
        if (stack_.empty()) {
            return;
        }
        Frame& frame = stack_.back();
        if (frame.kind == Kind::Object) {
            assert(frame.expecting_value);
            frame.expecting_value = false;
        } else {
            if (frame.has_items) {
                out_.push_back(',');
            }
            frame.has_items = true;
        }
    }

    void close(Kind kind, char terminator) {
        assert(!stack_.empty() && stack_.back().kind == kind);
        assert(kind != Kind::Object || !stack_.back().expecting_value);
        stack_.pop_back();
        out_.push_back(terminator);
    }

    std::string out_;
    std::vector<Frame> stack_;
};

} // namespace saku_json

#endif // SAKU_JSON_WRITER_H
