// Flot de contrôle chargé : boucles imbriquées, sorties anticipées, switch et
// entiers 64 bits. Les compilateurs des pilotes restructurent ce genre de code,
// et c'est là qu'ils se trompent le plus volontiers.

StructuredBuffer<uint> Entree : register(t0);
RWStructuredBuffer<uint64_t> Sortie : register(u0);

uint64_t melanger(uint64_t x)
{
    x ^= x >> 33;
    x *= 0xff51afd7ed558ccdULL;
    x ^= x >> 29;
    return x;
}

[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint64_t etat = id.x + 1;

    for (uint i = 0; i < 16; ++i)
    {
        uint v = Entree[(id.x + i) & 1023];
        if (v == 0)
            continue;

        for (uint j = 0; j < (v & 7); ++j)
        {
            switch ((v >> j) & 3)
            {
            case 0:
                etat = melanger(etat + v);
                break;
            case 1:
                etat ^= (uint64_t)v << (j * 8);
                break;
            case 2:
                if ((etat & 1) != 0)
                {
                    etat >>= 1;
                    continue;
                }
                etat += j;
                break;
            default:
                etat = ~etat;
                break;
            }

            if (etat == 0)
                break;
        }

        if ((etat >> 60) == 0xF)
            break;
    }

    Sortie[id.x] = etat;
}
