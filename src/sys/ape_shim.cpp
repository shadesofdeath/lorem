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
        const bool ok = r == 0 && done == nBytesToWrite;
        m_failed = m_failed || !ok;
        return ok ? APE_ERROR_SUCCESS : APE_ERROR_IO_WRITE;
    }

    int Seek(int64 nPosition, SeekMethod nMethod) override {
        // Like the SDK's Windows reader, an offset from the end always points backwards.
        if (nMethod == SeekFileEnd && nPosition > 0)
            nPosition = -nPosition;
        const bool ok = m_io.seek(m_io.ctx, nPosition, static_cast<int>(nMethod)) == 0;
        m_failed = m_failed || !ok;
        return ok ? APE_ERROR_SUCCESS : APE_ERROR_UNDEFINED;
    }

    // A write or seek failed at some point. The compressor ignores some of those
    // results (the header written by StartEx, the seek back in Finish), so the
    // compression entry points check this as well.
    bool failed() const { return m_failed; }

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
    bool m_failed = false;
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

struct Compressor {
    explicit Compressor(const lorem_ape_io &callbacks) : io(callbacks) {}

    Compressor(const Compressor &) = delete;
    Compressor &operator=(const Compressor &) = delete;

    // Declared first, destroyed last: the compressor writes through it until deleted
    // (deleting it also stops and joins its worker thread).
    CallbackIO io;
    std::unique_ptr<IAPECompress> enc;
    int64 block_align = 0;
    // A call failed or Finish ran: only lorem_ape_compressor_close is left.
    bool done = false;
};

// The checks CAPECompressCreate::Start makes, made up front: StartEx does not pass its
// result on, and a compressor that was never started must not be fed.
int check_format(int rate, int channels, int bits, int is_float, int level) {
    if (rate <= 0)
        return APE_ERROR_BAD_PARAMETER;
    if (channels < APE_MINIMUM_CHANNELS || channels > APE_MAXIMUM_CHANNELS)
        return APE_ERROR_INPUT_FILE_UNSUPPORTED_CHANNEL_COUNT;
    if (bits != 8 && bits != 16 && bits != 24 && bits != 32)
        return APE_ERROR_INPUT_FILE_UNSUPPORTED_BIT_DEPTH;
    if (is_float && bits != 32)
        return APE_ERROR_INPUT_FILE_UNSUPPORTED_BIT_DEPTH;
    if (level != APE_COMPRESSION_LEVEL_FAST && level != APE_COMPRESSION_LEVEL_NORMAL &&
        level != APE_COMPRESSION_LEVEL_HIGH && level != APE_COMPRESSION_LEVEL_EXTRA_HIGH &&
        level != APE_COMPRESSION_LEVEL_INSANE)
        return APE_ERROR_BAD_PARAMETER;
    return APE_ERROR_SUCCESS;
}

// What a successful start writes (CAPECompressCreate::InitializeFile): descriptor, header
// and an empty seek table with one entry per frame of the maximum length.
int64 start_bytes(int level, int64 align, int64 max_audio_bytes) {
    int64 blocks_per_frame = 73728;
    if (level == APE_COMPRESSION_LEVEL_EXTRA_HIGH)
        blocks_per_frame *= 4;
    else if (level == APE_COMPRESSION_LEVEL_INSANE)
        blocks_per_frame *= 16;
    const int64 blocks = max_audio_bytes == APE_MAX_AUDIO_BYTES_UNKNOWN ? int64(0xFFFFFFFF)
                                                                         : max_audio_bytes / align;
    const int64 frames = (blocks + blocks_per_frame - 1) / blocks_per_frame;
    return int64(sizeof(APE_DESCRIPTOR)) + int64(sizeof(APE_HEADER)) + frames * 4;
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

// Starts compressing interleaved little-endian PCM (16/24/32-bit signed, 8-bit unsigned,
// or 32-bit float when `is_float`) into an APE file written through `io`, which must stay
// valid until lorem_ape_compressor_close. `level` is 1000 (fast) … 5000 (insane).
// `max_audio_bytes` bounds the input and sizes the seek table; -1 means unknown (room for
// 2^32 blocks). Returns NULL and an APE_ERROR_* code on failure.
void *lorem_ape_compressor_start(const lorem_ape_io *io, int rate, int channels, int bits,
                                 int is_float, int level, int64_t max_audio_bytes, int *error) {
    int err = io == APE_NULL ? APE_ERROR_BAD_PARAMETER
                             : check_format(rate, channels, bits, is_float, level);
    Compressor *c = APE_NULL;
    if (err == APE_ERROR_SUCCESS) {
        try {
            WAVEFORMATEX wfe;
            FillWaveFormatEx(&wfe, is_float ? WAVE_FORMAT_IEEE_FLOAT : WAVE_FORMAT_PCM, rate,
                             bits, channels);
            const int64 align = wfe.nBlockAlign;
            // At least one block and at most 2^32 - 1 (the seek table counts blocks in 32
            // bits); anything else would leave the compressor without a seek table.
            if (max_audio_bytes != APE_MAX_AUDIO_BYTES_UNKNOWN &&
                (max_audio_bytes < align || max_audio_bytes / align > int64(0xFFFFFFFF)))
                err = APE_ERROR_BAD_PARAMETER;
            if (err == APE_ERROR_SUCCESS) {
                c = new Compressor(*io);
                c->block_align = align;
                c->enc.reset(CreateIAPECompress(&err));
                if (!c->enc || err != APE_ERROR_SUCCESS) {
                    if (err == APE_ERROR_SUCCESS)
                        err = APE_ERROR_UNDEFINED;
                } else {
                    err = c->enc->StartEx(&c->io, &wfe, is_float != 0, max_audio_bytes, level,
                                          APE_NULL, APE_CREATE_WAV_HEADER_ON_DECOMPRESSION);
                    // StartEx reports success even when the file could not be initialised.
                    if (err == APE_ERROR_SUCCESS && c->io.failed())
                        err = APE_ERROR_IO_WRITE;
                    else if (err == APE_ERROR_SUCCESS &&
                             c->io.GetPosition() != start_bytes(level, align, max_audio_bytes))
                        err = APE_ERROR_UNDEFINED;
                }
                if (err != APE_ERROR_SUCCESS) {
                    delete c;
                    c = APE_NULL;
                }
            }
        } catch (...) {
            delete c;
            c = APE_NULL;
            err = APE_ERROR_UNDEFINED;
        }
    }
    if (error != APE_NULL)
        *error = c != APE_NULL ? APE_ERROR_SUCCESS : err;
    return c;
}

// Compresses `bytes` of PCM (whole blocks). After a failure only close is left.
int lorem_ape_compressor_add(void *handle, const unsigned char *pcm, int64_t bytes) {
    Compressor *c = static_cast<Compressor *>(handle);
    if (c == APE_NULL || (pcm == APE_NULL && bytes > 0) || bytes < 0)
        return APE_ERROR_BAD_PARAMETER;
    if (c->done)
        return APE_ERROR_UNDEFINED;
    if (bytes % c->block_align != 0)
        return APE_ERROR_BAD_PARAMETER;
    if (bytes == 0)
        return APE_ERROR_SUCCESS;
    try {
        // AddData only reads the input (it copies it into the compressor's buffer).
        int64 r = c->enc->AddData(const_cast<unsigned char *>(pcm), bytes);
        if (r == APE_ERROR_SUCCESS && c->io.failed())
            r = APE_ERROR_IO_WRITE;
        if (r != APE_ERROR_SUCCESS)
            c->done = true;
        return static_cast<int>(r);
    } catch (...) {
        c->done = true;
        return APE_ERROR_UNDEFINED;
    }
}

// Compresses what is buffered and completes the file (header, seek table, MD5).
int lorem_ape_compressor_finish(void *handle) {
    Compressor *c = static_cast<Compressor *>(handle);
    if (c == APE_NULL)
        return APE_ERROR_BAD_PARAMETER;
    if (c->done)
        return APE_ERROR_UNDEFINED;
    c->done = true;
    try {
        int r = c->enc->Finish(APE_NULL, 0, 0);
        if (r == APE_ERROR_SUCCESS && c->io.failed())
            r = APE_ERROR_IO_WRITE;
        return r;
    } catch (...) {
        return APE_ERROR_UNDEFINED;
    }
}

// Releases a compressor (finished or not); the file it wrote stays as it is.
void lorem_ape_compressor_close(void *handle) {
    try {
        delete static_cast<Compressor *>(handle);
    } catch (...) {
    }
}

}  // extern "C"
