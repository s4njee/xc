#define _XOPEN_SOURCE 700
#include <locale.h>
#include <stddef.h>
#include <wchar.h>
#include <wctype.h>

/* Keep the system's mbstate_t layout on the C side. Do not change the
   process-wide locale or the locale used by member matching. */
size_t xc_locale_character(locale_t locale, const unsigned char *input,
                           size_t size, int *printable)
{
    locale_t prior = uselocale(locale);
    mbstate_t state = {0};
    size_t used = 0;
    *printable = 1;
    do {
        wchar_t ch;
        size_t n = mbrtowc(&ch, (const char *)input + used, size - used, &state);
        if (n == (size_t)-2) {
            *printable = 0;
            used = size;
            break;
        }
        if (n == (size_t)-1 || n == 0) {
            *printable = 0;
            break;
        }
        used += n;
        *printable &= iswprint(ch) != 0;
    } while (used < size && !mbsinit(&state));
    uselocale(prior);
    return used ? used : 1;
}
