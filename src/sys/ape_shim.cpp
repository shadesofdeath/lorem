// C interface over the Monkey's Audio SDK (third_party/mac) for src/sys/ape.rs.
//
// * All file access goes through Rust callbacks (`lorem_ape_io`), so Unicode and long
//   paths, sharing modes and errors behave like every other file the player opens.
// * Every entry point catches C++ exceptions: none may unwind into Rust.

#include <memory>

#include "All.h"
#include "IAPEIO.h"
#include "MACLib.h"

using namespace APE;

extern "C" {

// File callbacks; each returns 0 on success. `read` fills as much of the buffer as it
// can and reports the count in `done` (short at the end of the file).
typedef struct lorem_ape_io {
    void *ctx;
    int (*read)(void *ctx, void *buf, int64_t len, int64_t *done);
    int (*write)(void *ctx, const void *buf, int64_t len, int64_t *done);
    // whence: 0 = begin, 1 = current, 2 = end
    int (*seek)(void *ctx, int64_t pos, int whence);
    int64_t (*tell)(void *ctx);
    int64_t (*size)(void *ctx);
    int (*truncate)(void *ctx);
} lorem_ape_io;

typedef struct lorem_ape_info {
    int64_t total_blocks;
    int32_t sample_rate;
    int32_t channels;
    int32_t bits;
    int32_t block_align;
    int32_t format_flags;
    int32_t file_version;
    int32_t compression_level;
    int32_t average_bitrate;
} lorem_ape_info;

}  // extern "C"

namespace {

class CallbackIO final : public IAPEIO {
public:
    explicit CallbackIO(const lorem_ape_io &io) : m_io(io) {}

    int Open(const str_utfn *, bool) override { return APE_ERROR_SUCCESS; }
    int Close() override { return APE_ERROR_SUCCESS; }

    int Read(void *pBuffer, int64 nBytesToRead, int64 *pBytesRead) override {
        int64_t done = 0;
        if (nBytesToRead > 0)
            m_io.read(m_io.ctx, pBuffer, nBytesToRead, &done);
        if (pBytesRead != APE_NULL)
            *pBytesRead = done;
        // Like the SDK's Windows reader: a partial read succeeds, reading nothing fails.
        return (done > 0 || nBytesToRead <= 0) ? APE_ERROR_SUCCESS : APE_ERROR_IO_READ;
    }

    int Write(const void *pBuffer, int64 nBytesToWrite, int64 *pBytesWritten) override {
        int64_t done = 0;
        const int r = m_io.write(m_io.ctx, pBuffer, nBytesToWrite, &done);
        if (pBytesWritten != APE_NULL)
            *pBytesWritten = done;
        return (r == 0 && done == nBytesToWrite) ? APE_ERROR_SUCCESS : APE_ERROR_IO_WRITE;
    }

    int Seek(int64 nPosition, SeekMethod nMethod) override {
        // Like the SDK's Windows reader, an offset from the end always points backwards.
        if (nMethod == SeekFileEnd && nPosition > 0)
            nPosition = -nPosition;
        return m_io.seek(m_io.ctx, nPosition, static_cast<int>(nMethod)) == 0 ? APE_ERROR_SUCCESS
                                                                               : APE_ERROR_UNDEFINED;
    }

    int Create(const str_utfn *) override { return APE_ERROR_UNDEFINED; }
    int Delete() override { return APE_ERROR_UNDEFINED; }

    int SetEOF() override {
        return m_io.truncate(m_io.ctx) == 0 ? APE_ERROR_SUCCESS : APE_ERROR_IO_WRITE;
    }

    unsigned char *GetBuffer(int *pnBufferBytes) override {
        if (pnBufferBytes != APE_NULL)
            *pnBufferBytes = 0;
        return APE_NULL;
    }

    int64 GetPosition() override { return m_io.tell(m_io.ctx); }
    int64 GetSize() override { return m_io.size(m_io.ctx); }

private:
    lorem_ape_io m_io;
};

struct Decoder {
    explicit Decoder(const lorem_ape_io &callbacks) : io(callbacks) {}
    ~Decoder() { delete dec; }

    Decoder(const Decoder &) = delete;
    Decoder &operator=(const Decoder &) = delete;

    // Declared first, destroyed last: the decompressor reads through it until deleted.
    CallbackIO io;
    IAPEDecompress *dec = APE_NULL;
};

int32_t info_field(IAPEDecompress *dec, IAPEInfo::APE_INFO_FIELDS field) {
    return static_cast<int32_t>(dec->GetInfo(field));
}

}  // namespace

extern "C" {

// Opens a decoder over `io` (which must stay valid until lorem_ape_decoder_close).
// Returns NULL and an APE_ERROR_* code on failure.
void *lorem_ape_decoder_open(const lorem_ape_io *io, int *error) {
    int err = APE_ERROR_UNDEFINED;
    Decoder *d = APE_NULL;
    try {
        if (io != APE_NULL) {
            d = new Decoder(*io);
            d->dec = CreateIAPEDecompressEx(&d->io, &err);
            if (d->dec == APE_NULL || err != APE_ERROR_SUCCESS) {
                if (err == APE_ERROR_SUCCESS)
                    err = APE_ERROR_UNDEFINED;
                delete d;
                d = APE_NULL;
            }
        }
    } catch (...) {
        delete d;
        d = APE_NULL;
        err = APE_ERROR_UNDEFINED;
    }
    if (error != APE_NULL)
        *error = d != APE_NULL ? APE_ERROR_SUCCESS : err;
    return d;
}

void lorem_ape_decoder_close(void *handle) {
    try {
        delete static_cast<Decoder *>(handle);
    } catch (...) {
    }
}

int lorem_ape_decoder_info(void *handle, lorem_ape_info *out) {
    if (handle == APE_NULL || out == APE_NULL)
        return APE_ERROR_BAD_PARAMETER;
    try {
        IAPEDecompress *dec = static_cast<Decoder *>(handle)->dec;
        out->total_blocks = dec->GetInfo(IAPEInfo::APE_DECOMPRESS_TOTAL_BLOCKS);
        out->sample_rate = info_field(dec, IAPEInfo::APE_INFO_SAMPLE_RATE);
        out->channels = info_field(dec, IAPEInfo::APE_INFO_CHANNELS);
        out->bits = info_field(dec, IAPEInfo::APE_INFO_BITS_PER_SAMPLE);
        out->block_align = info_field(dec, IAPEInfo::APE_INFO_BLOCK_ALIGN);
        out->format_flags = info_field(dec, IAPEInfo::APE_INFO_FORMAT_FLAGS);
        out->file_version = info_field(dec, IAPEInfo::APE_INFO_FILE_VERSION);
        out->compression_level = info_field(dec, IAPEInfo::APE_INFO_COMPRESSION_LEVEL);
        out->average_bitrate = info_field(dec, IAPEInfo::APE_INFO_AVERAGE_BITRATE);
        return APE_ERROR_SUCCESS;
    } catch (...) {
        return APE_ERROR_UNDEFINED;
    }
}

// Decodes up to `blocks` blocks (frames) of little-endian PCM (8-bit unsigned, 16/24/32-bit
// signed or 32-bit float) into `buf`. A damaged frame comes back as silence together with
// an error code, so `*got` is meaningful even when the result is not 0.
int lorem_ape_decoder_read(void *handle, unsigned char *buf, int64_t blocks, int64_t *got) {
    if (got != APE_NULL)
        *got = 0;
    if (handle == APE_NULL || buf == APE_NULL || got == APE_NULL)
        return APE_ERROR_BAD_PARAMETER;
    try {
        int64 retrieved = 0;
        const int r = static_cast<Decoder *>(handle)->dec->GetData(buf, blocks, &retrieved, APE_NULL);
        *got = retrieved;
        return r;
    } catch (...) {
        return APE_ERROR_UNDEFINED;
    }
}

// Seeks to block (frame) `block`, sample exact.
int lorem_ape_decoder_seek(void *handle, int64_t block) {
    if (handle == APE_NULL)
        return APE_ERROR_BAD_PARAMETER;
    try {
        return static_cast<Decoder *>(handle)->dec->Seek(block);
    } catch (...) {
        return APE_ERROR_UNDEFINED;
    }
}

// Compresses `bytes` of interleaved little-endian PCM (16/24/32-bit signed, 8-bit unsigned,
// or 32-bit float when `is_float`) into an APE file written through `io`.
// `level` is 1000 (fast) … 5000 (insane).
int lorem_ape_compress(const lorem_ape_io *io, const unsigned char *pcm, int64_t bytes, int rate,
                       int channels, int bits, int is_float, int level) {
    if (io == APE_NULL || (pcm == APE_NULL && bytes > 0) || bytes < 0 || rate <= 0)
        return APE_ERROR_BAD_PARAMETER;
    if (channels < APE_MINIMUM_CHANNELS || channels > APE_MAXIMUM_CHANNELS)
        return APE_ERROR_INPUT_FILE_UNSUPPORTED_CHANNEL_COUNT;
    if (bits != 8 && bits != 16 && bits != 24 && bits != 32)
        return APE_ERROR_INPUT_FILE_UNSUPPORTED_BIT_DEPTH;
    if (is_float && bits != 32)
        return APE_ERROR_INPUT_FILE_UNSUPPORTED_BIT_DEPTH;
    try {
        CallbackIO out(*io);
        WAVEFORMATEX wfe;
        FillWaveFormatEx(&wfe, is_float ? WAVE_FORMAT_IEEE_FLOAT : WAVE_FORMAT_PCM, rate, bits,
                         channels);
        const int64 align = wfe.nBlockAlign;
        if (align <= 0 || bytes % align != 0)
            return APE_ERROR_BAD_PARAMETER;
        int err = APE_ERROR_SUCCESS;
        std::unique_ptr<IAPECompress> enc(CreateIAPECompress(&err));
        if (!enc || err != APE_ERROR_SUCCESS)
            return err != APE_ERROR_SUCCESS ? err : APE_ERROR_UNDEFINED;
        int r = enc->StartEx(&out, &wfe, is_float != 0, bytes, level, APE_NULL,
                             APE_CREATE_WAV_HEADER_ON_DECOMPRESSION);
        if (r != APE_ERROR_SUCCESS)
            return r;
        // Whole blocks, about 1 MiB per call.
        const int64 chunk = ((int64(1) << 20) / align + 1) * align;
        int64 done = 0;
        while (done < bytes) {
            const int64 n = APE_MIN(chunk, bytes - done);
            const int64 added = enc->AddData(const_cast<unsigned char *>(pcm + done), n);
            if (added != APE_ERROR_SUCCESS)
                return static_cast<int>(added);
            done += n;
        }
        return enc->Finish(APE_NULL, 0, 0);
    } catch (...) {
        return APE_ERROR_UNDEFINED;
    }
}

}  // extern "C"
