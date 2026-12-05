package types //nolint:revive

import (
	"math"
	"testing"

	"github.com/stretchr/testify/require"

	"github.com/oasisprotocol/oasis-sdk/client-sdk/go/crypto/signature"
	"github.com/oasisprotocol/oasis-sdk/client-sdk/go/crypto/signature/ed25519"
)

func TestMultisigConfigValidateBasic(t *testing.T) {
	require := require.New(t)

	pka := ed25519.NewPublicKey("CgAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")
	pkb := ed25519.NewPublicKey("CwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")
	pkac := ed25519.NewPublicKey("CgAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")

	dummyPKA := PublicKey{PublicKey: &pka}
	dummyPKB := PublicKey{PublicKey: &pkb}
	dummyPKAc := PublicKey{PublicKey: &pkac}

	config := MultisigConfig{
		Signers: []MultisigSigner{
			{
				PublicKey: dummyPKA,
				Weight:    0,
			},
		},
		Threshold: 0,
	}
	require.Error(config.ValidateBasic(), "zero threshold")

	config = MultisigConfig{
		Signers: []MultisigSigner{
			{
				PublicKey: dummyPKA,
				Weight:    1,
			},
			{
				PublicKey: dummyPKA,
				Weight:    1,
			},
		},
		Threshold: 1,
	}
	require.Error(config.ValidateBasic(), "duplicate key")

	config = MultisigConfig{
		Signers: []MultisigSigner{
			{
				PublicKey: dummyPKA,
				Weight:    1,
			},
			{
				PublicKey: dummyPKAc,
				Weight:    1,
			},
		},
		Threshold: 1,
	}
	require.Error(config.ValidateBasic(), "duplicate key")

	config = MultisigConfig{
		Signers: []MultisigSigner{
			{
				PublicKey: dummyPKA,
				Weight:    1,
			},
			{
				PublicKey: dummyPKB,
				Weight:    0,
			},
		},
		Threshold: 1,
	}
	require.Error(config.ValidateBasic(), "zero weight key")
}

func TestMultisigConfigValidateBasic2(t *testing.T) {
	require := require.New(t)

	dummyPKA := PublicKey{PublicKey: ed25519.NewPublicKey("CgAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")}
	dummyPKB := PublicKey{PublicKey: ed25519.NewPublicKey("CwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")}

	config := MultisigConfig{
		Signers: []MultisigSigner{
			{
				PublicKey: dummyPKA,
				Weight:    1,
			},
			{
				PublicKey: dummyPKB,
				Weight:    math.MaxUint64,
			},
		},
		Threshold: 1,
	}
	require.Error(config.ValidateBasic(), "weight overflow")

	config = MultisigConfig{
		Signers: []MultisigSigner{
			{
				PublicKey: dummyPKA,
				Weight:    1,
			},
			{
				PublicKey: dummyPKB,
				Weight:    1,
			},
		},
		Threshold: 3,
	}
	require.Error(config.ValidateBasic(), "impossible threshold")

	config = MultisigConfig{
		Signers: []MultisigSigner{
			{
				PublicKey: dummyPKA,
				Weight:    1,
			},
			{
				PublicKey: dummyPKB,
				Weight:    1,
			},
		},
		Threshold: 2,
	}
	require.NoError(config.ValidateBasic(), "this one should be fine")
}

func TestMultisigConfigBatch(t *testing.T) {
	require := require.New(t)

	dummyPKA := ed25519.NewPublicKey("CgAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")
	dummyPKB := ed25519.NewPublicKey("CwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")
	dummyPKC := ed25519.NewPublicKey("DAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")
	config := MultisigConfig{
		Signers: []MultisigSigner{
			{
				PublicKey: PublicKey{dummyPKA},
				Weight:    1,
			},
			{
				PublicKey: PublicKey{dummyPKB},
				Weight:    1,
			},
			{
				PublicKey: PublicKey{dummyPKC},
				Weight:    2,
			},
		},
		Threshold: 2,
	}
	dummySigA := []byte("a")
	dummySigB := []byte("b")
	dummySigC := []byte("c")

	_, _, err := config.Batch([][]byte{dummySigA, nil, nil})
	require.Error(err, "insufficient weight")

	pks, sigs, err := config.Batch([][]byte{dummySigA, dummySigB, nil})
	require.NoError(err, "sufficient weight ab")
	require.Equal([]signature.PublicKey{dummyPKA, dummyPKB}, pks)
	require.Equal([][]byte{dummySigA, dummySigB}, sigs)

	pks, sigs, err = config.Batch([][]byte{nil, nil, dummySigC})
	require.NoError(err, "sufficient weight c")
	require.Equal([]signature.PublicKey{dummyPKC}, pks)
	require.Equal([][]byte{dummySigC}, sigs)

	pks, sigs, err = config.Batch([][]byte{dummySigA, dummySigB, dummySigC})
	require.NoError(err, "sufficient weight abc")
	require.Equal([]signature.PublicKey{dummyPKA, dummyPKB, dummyPKC}, pks)
	require.Equal([][]byte{dummySigA, dummySigB, dummySigC}, sigs)

	_, _, err = config.Batch([][]byte{dummySigA, dummySigB})
	require.Error(err, "too few signature slots")

	_, _, err = config.Batch([][]byte{dummySigA, dummySigB, nil, nil})
	require.Error(err, "too many signature slots")
}
