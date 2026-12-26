// Intrinsèques « wave ». La taille d'une vague change d'un constructeur à l'autre
// (64 voies sur Radeon, 32 sur GeForce, 8 à 32 sur Intel) : un bon endroit où
// chercher les écarts entre pilotes.

StructuredBuffer<uint> Entree : register(t0);
RWStructuredBuffer<uint> Sortie : register(u0);

[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint valeur = Entree[id.x];

    uint voies = WaveGetLaneCount();
    uint somme = WaveActiveSum(valeur);
    uint prefixe = WavePrefixSum(valeur);
    uint premier = WaveReadLaneFirst(valeur);
    uint4 impairs = WaveActiveBallot((valeur & 1) != 0);
    bool petits = WaveActiveAllTrue(valeur < 1000);

    uint resultat = somme + prefixe * voies + premier;
    resultat += countbits(impairs.x) + countbits(impairs.y);
    resultat += petits ? 1 : 0;

    if (WaveIsFirstLane())
        resultat ^= WaveActiveBitXor(valeur);

    Sortie[id.x] = resultat;
}
